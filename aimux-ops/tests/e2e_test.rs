//! End-to-end tests: verify generate_text / stream_text user-facing API
//! works with multiple native-protocol providers via wiremock.
//!
//! Covers openai + anthropic + google + mistral + cohere full round-trips
//! (request shape → JSON / SSE response → aggregated assertions). Protocol
//! response fixtures mirror the per-provider wiremock test files
//! (`google_model_test.rs` / `mistral_model_test.rs` / `cohere_model_test.rs`).

use aimux_core::generate::{GenerateTextOptions, IncludeOptions, generate_text, stream_text};
use aimux_core::generate_text::TextStreamPart;
use aimux_core::generate_text::ToolCall;
use aimux_core::prompt::ToolChoice;
use aimux_provider::content::{AssistantContentPart, ToolContentPart, ToolResultOutput};
use aimux_provider::error::AiMuxError;
use aimux_provider::tool::{FunctionTool, Tool};
use aimux_provider::types::FinishReasonUnified;
use aimux_provider_utils::message::ModelMessage;
use aimux_providers::anthropic::{AnthropicProvider, AnthropicProviderSettings, create_anthropic};
use aimux_providers::openai::{OpenAIProvider, OpenAIProviderSettings, create_openai};
use aimux_providers::{
    CohereProviderSettings, GoogleProviderSettings, MistralProviderSettings, create_cohere,
    create_google, create_mistral,
};

/// The native Anthropic package pointed at a mock server.
fn anthropic_at(server_uri: String, key: &str) -> AnthropicProvider {
    create_anthropic(AnthropicProviderSettings {
        api_key: Some(key.to_string()),
        base_url: Some(format!("{server_uri}/v1")),
        ..Default::default()
    })
    .expect("valid settings")
}

/// The native OpenAI package pointed at a mock server.
fn openai_at(base_url: String, key: &str) -> OpenAIProvider {
    create_openai(OpenAIProviderSettings {
        api_key: Some(key.to_string()),
        base_url: Some(base_url),
        ..Default::default()
    })
    .unwrap()
}
use futures::StreamExt;
use serde_json::json;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::*};

/// Deserialize the (first) recorded request body of a wiremock server.
async fn received_json_body(server: &MockServer) -> serde_json::Value {
    let requests = server
        .received_requests()
        .await
        .expect("requests should be recorded");
    assert!(!requests.is_empty(), "expected at least one request");
    serde_json::from_slice(&requests[0].body).expect("request body is JSON")
}

// ─────────────────────────────────────────────────────────────────
// OpenAI end-to-end
// ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn e2e_openai_generate_text() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-test",
            "model": "gpt-4o",
            "choices": [{
                "message": {"role": "assistant", "content": "Rust is a systems programming language."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 8, "total_tokens": 18}
        })))
        .mount(&server)
        .await;

    let provider = openai_at(server.uri(), "test-key");
    let model = provider.chat("gpt-4o");

    let result = generate_text(&model, "What is Rust?", GenerateTextOptions::default())
        .await
        .expect("generate_text should succeed");

    assert_eq!(result.text(), "Rust is a systems programming language.");
    assert_eq!(result.finish_reason(), FinishReasonUnified::Stop);
    assert_eq!(result.usage().input_tokens, Some(10));
    assert_eq!(result.usage().output_tokens, Some(8));
    assert!(result.tool_calls().is_empty());
}

#[tokio::test]
async fn e2e_openai_stream_text() {
    let server = MockServer::start().await;

    let sse_body = concat!(
        "data: {\"id\":\"1\",\"model\":\"gpt-4o\",\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
        "data: {\"id\":\"1\",\"model\":\"gpt-4o\",\"choices\":[{\"delta\":{\"content\":\" world\"}}]}\n\n",
        "data: {\"id\":\"1\",\"model\":\"gpt-4o\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let provider = openai_at(server.uri(), "test-key");
    let model = provider.chat("gpt-4o");

    let result = stream_text(&model, "Say hello", GenerateTextOptions::default())
        .await
        .expect("stream_text should succeed");

    let text = result.text().await.expect("should collect text");
    assert_eq!(text, "Hello world");
}

/// Strict stream mode (#403, #568): a bare EOF without `finish_reason` or
/// `[DONE]` ends `stream_text` at the strict failure (no `FinishStep` or
/// `Finish` follows it), while a clean `data: [DONE]` after text output
/// recovers with `FinishReasonUnified::Interrupted` and preserves the text.
#[tokio::test]
async fn e2e_openai_stream_text_ends_at_a_strict_failure() {
    let is_finish = |item: &Result<TextStreamPart, AiMuxError>| {
        matches!(
            item,
            Ok(TextStreamPart::FinishStep { .. } | TextStreamPart::Finish { .. })
        )
    };

    // 1. Bare EOF without `[DONE]` or `finish_reason` fails in strict mode.
    let eof_server = MockServer::start().await;
    let eof_body = "data: {\"id\":\"1\",\"model\":\"gpt-4o\",\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n";
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(eof_body),
        )
        .mount(&eof_server)
        .await;
    let eof_model = openai_at(eof_server.uri(), "test-key").chat("gpt-4o");

    let lenient: Vec<_> = stream_text(&eof_model, "Say hello", GenerateTextOptions::default())
        .await
        .expect("stream_text should start")
        .stream
        .collect()
        .await;
    assert!(lenient.iter().any(is_finish), "{lenient:?}");

    let strict_eof: Vec<_> = stream_text(
        &eof_model,
        "Say hello",
        GenerateTextOptions {
            strict_stream: Some(true),
            ..Default::default()
        },
    )
    .await
    .expect("stream_text should start")
    .stream
    .collect()
    .await;
    let Some(Err(AiMuxError::Other { message, cause })) = strict_eof.last() else {
        panic!("expected the strict failure to end the stream: {strict_eof:?}");
    };
    assert_eq!(
        message,
        "Strict stream: the stream ended without a finish_reason or [DONE]"
    );
    assert!(
        matches!(
            cause,
            Some(aimux_provider::error::ErrorCause::AiMux(error))
                if matches!(**error, AiMuxError::InvalidResponseData { .. })
        ),
        "{cause:?}"
    );
    assert!(!strict_eof.iter().any(is_finish), "{strict_eof:?}");
    assert_eq!(
        strict_eof.iter().filter(|item| item.is_err()).count(),
        1,
        "{strict_eof:?}"
    );

    // 2. Clean `data: [DONE]` after text without `finish_reason` completes
    // with `FinishReasonUnified::Interrupted` and preserves the text.
    let done_server = MockServer::start().await;
    let done_body = concat!(
        "data: {\"id\":\"1\",\"model\":\"gpt-4o\",\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
        "data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(done_body),
        )
        .mount(&done_server)
        .await;
    let done_model = openai_at(done_server.uri(), "test-key").chat("gpt-4o");

    let strict_done = stream_text(
        &done_model,
        "Say hello",
        GenerateTextOptions {
            strict_stream: Some(true),
            ..Default::default()
        },
    )
    .await
    .expect("stream_text should start")
    .consume()
    .await
    .expect("clean [DONE] with text should complete in strict mode");
    assert_eq!(strict_done.text(), "Hello");
    assert_eq!(
        strict_done.finish_reason(),
        FinishReasonUnified::Interrupted
    );
}

#[tokio::test]
async fn e2e_openai_generate_with_tools() {
    let server = MockServer::start().await;

    // First call: model requests a tool call
    // Second call: model returns final text after tool result
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-1",
            "model": "gpt-4o",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_abc",
                        "function": {"name": "get_weather", "arguments": "{\"location\":\"Tokyo\"}"}
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30}
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-2",
            "model": "gpt-4o",
            "choices": [{
                "message": {"role": "assistant", "content": "The weather in Tokyo is sunny."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 30, "completion_tokens": 8, "total_tokens": 38}
        })))
        .mount(&server)
        .await;

    let provider = openai_at(server.uri(), "test-key");
    let model = provider.chat("gpt-4o");

    let result = generate_text(
        &model,
        vec![ModelMessage::user("What's the weather in Tokyo?")],
        GenerateTextOptions {
            tools: Some(
                vec![Tool::Function(FunctionTool {
                    name: "get_weather".to_string(),
                    description: Some("Get weather for a location".to_string()),
                    input_schema: json!({
                        "type": "object",
                        "properties": {
                            "location": {"type": "string"}
                        },
                        "required": ["location"]
                    }),
                    strict: None,
                    provider_options: None,
                    input_examples: None,
                })]
                .into(),
            ),
            ..Default::default()
        },
    )
    .await
    .expect("generate_text should succeed");

    // The first call should return a tool call
    assert_eq!(result.finish_reason(), FinishReasonUnified::ToolCalls);
    assert_eq!(result.tool_calls().len(), 1);
    assert_eq!(result.tool_calls()[0].tool_name, "get_weather");
    assert_eq!(result.tool_calls()[0].input["location"], "Tokyo");
}

#[tokio::test]
async fn e2e_openai_error_401() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(401).set_body_json(json!({
            "error": {"message": "Invalid API key", "type": "invalid_request_error"}
        })))
        .mount(&server)
        .await;

    let provider = openai_at(server.uri(), "test-key");
    let model = provider.chat("gpt-4o");

    let result = generate_text(&model, "test", GenerateTextOptions::default()).await;

    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        matches!(err, ref e if e.status_code() == Some(401)),
        "expected Auth error, got {err:?}"
    );
}

// ─────────────────────────────────────────────────────────────────
// Anthropic end-to-end
// ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn e2e_anthropic_generate_text() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "msg_test",
            "model": "claude-3-5-sonnet-20241022",
            "content": [{"type": "text", "text": "Rust is memory-safe."}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 12, "output_tokens": 5}
        })))
        .mount(&server)
        .await;

    let provider = anthropic_at(server.uri(), "test-key");
    let model = provider.messages("claude-3-5-sonnet-20241022");

    let result = generate_text(
        &model,
        vec![ModelMessage::user("What is Rust?")],
        GenerateTextOptions::default(),
    )
    .await
    .expect("generate_text should succeed");

    assert_eq!(result.text(), "Rust is memory-safe.");
    assert_eq!(result.finish_reason(), FinishReasonUnified::Stop);
    assert_eq!(result.usage().input_tokens, Some(12));
    assert_eq!(result.usage().output_tokens, Some(5));
}

#[tokio::test]
async fn e2e_anthropic_stream_text() {
    let server = MockServer::start().await;

    let sse_body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-3\",\"usage\":{\"input_tokens\":5}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"!\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let provider = anthropic_at(server.uri(), "test-key");
    let model = provider.messages("claude-3-5-sonnet-20241022");

    let result = stream_text(
        &model,
        vec![ModelMessage::user("Say hello")],
        GenerateTextOptions::default(),
    )
    .await
    .expect("stream_text should succeed");

    let text = result.text().await.expect("should collect text");
    assert_eq!(text, "Hello!");
}

#[tokio::test]
async fn e2e_anthropic_error_429() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(429).set_body_json(json!({
            "error": {"message": "Rate limit exceeded", "type": "rate_limit_error"}
        })))
        .mount(&server)
        .await;

    let provider = anthropic_at(server.uri(), "test-key");
    let model = provider.messages("claude-3-5-sonnet-20241022");

    let result = generate_text(&model, "test", GenerateTextOptions::default()).await;

    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        matches!(
            err,
            AiMuxError::Retry(ref retry)
                if retry.errors.len() == 3
                    && retry.errors.iter().all(|attempt| attempt.status_code() == Some(429))
        ),
        "expected RetryError with three 429 attempts, got {err:?}"
    );
}

// ─────────────────────────────────────────────────────────────────
// Stream part sequence verification
// ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn e2e_openai_stream_part_sequence() {
    let server = MockServer::start().await;

    let sse_body = concat!(
        "data: {\"id\":\"1\",\"model\":\"gpt-4o\",\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n",
        "data: {\"id\":\"1\",\"model\":\"gpt-4o\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let provider = openai_at(server.uri(), "test-key");
    let model = provider.chat("gpt-4o");

    let result = stream_text(&model, "test", GenerateTextOptions::default())
        .await
        .expect("stream_text should succeed");

    let mut stream = result.stream;
    let mut parts = Vec::new();
    while let Some(part) = stream.next().await {
        parts.push(part.expect("stream part should be ok"));
    }

    // Expected sequence (the AI SDK's fullStream): Start, StartStep,
    // TextStart, TextDelta, TextEnd, FinishStep, Finish
    assert!(
        parts.len() >= 7,
        "expected at least 7 parts, got {}",
        parts.len()
    );

    assert!(matches!(parts[0], TextStreamPart::Start {}));
    assert!(matches!(parts[1], TextStreamPart::StartStep { .. }));

    // Last part must be Finish
    let last = parts.last().unwrap();
    assert!(matches!(last, TextStreamPart::Finish { .. }));

    // Must contain at least one TextDelta
    let has_text_delta = parts
        .iter()
        .any(|p| matches!(p, TextStreamPart::TextDelta { text, .. } if text == "Hi"));
    assert!(has_text_delta, "expected a TextDelta with 'Hi'");
}

#[tokio::test]
async fn e2e_anthropic_stream_part_sequence() {
    let server = MockServer::start().await;

    let sse_body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"claude-3\",\"usage\":{\"input_tokens\":5}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let provider = anthropic_at(server.uri(), "test-key");
    let model = provider.messages("claude-3-5-sonnet-20241022");

    let result = stream_text(&model, "test", GenerateTextOptions::default())
        .await
        .expect("stream_text should succeed");

    let mut stream = result.stream;
    let mut parts = Vec::new();
    while let Some(part) = stream.next().await {
        parts.push(part.expect("stream part should be ok"));
    }

    assert!(matches!(parts[0], TextStreamPart::Start {}));
    assert!(matches!(parts[1], TextStreamPart::StartStep { .. }));

    // Last part must be Finish
    let last = parts.last().unwrap();
    assert!(matches!(last, TextStreamPart::Finish { .. }));

    // Must contain at least one TextDelta
    let has_text_delta = parts
        .iter()
        .any(|p| matches!(p, TextStreamPart::TextDelta { text, .. } if text == "Hi"));
    assert!(has_text_delta, "expected a TextDelta with 'Hi'");
}

// ─────────────────────────────────────────────────────────────────
// Provider interchangeability: same user API, different providers
// ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn e2e_provider_interchangeability() {
    // Verify that the same generate_text call works with different providers
    // through the LanguageModel trait (the core goal of this SDK).

    // OpenAI
    let openai_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "1", "model": "gpt-4o",
            "choices": [{"message": {"role": "assistant", "content": "from-openai"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        })))
        .mount(&openai_server)
        .await;

    let openai = openai_at(openai_server.uri(), "key").chat("gpt-4o");

    let openai_result = generate_text(&openai, "test", GenerateTextOptions::default())
        .await
        .expect("openai generate should succeed");
    assert_eq!(openai_result.text(), "from-openai");

    // Anthropic
    let anthropic_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "1", "model": "claude-3",
            "content": [{"type": "text", "text": "from-anthropic"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 1, "output_tokens": 1}
        })))
        .mount(&anthropic_server)
        .await;

    let anthropic = anthropic_at(anthropic_server.uri(), "key").messages("claude-3");

    let anthropic_result = generate_text(&anthropic, "test", GenerateTextOptions::default())
        .await
        .expect("anthropic generate should succeed");
    assert_eq!(anthropic_result.text(), "from-anthropic");

    // Both use the same user-facing API (generate_text) and return the same result type
    assert_eq!(openai_result.finish_reason(), FinishReasonUnified::Stop);
    assert_eq!(anthropic_result.finish_reason(), FinishReasonUnified::Stop);
}

// ─────────────────────────────────────────────────────────────────
// Tool-call full round-trip: ToolCall → user executes → ToolResult → final text
// ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn e2e_openai_tool_call_round_trip() {
    let server = MockServer::start().await;

    // First call: model requests a tool call.
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-1",
            "model": "gpt-4o",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_abc",
                        "function": {"name": "get_weather", "arguments": "{\"location\":\"Tokyo\"}"}
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30}
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;

    // Second call: model returns final text after receiving the tool result.
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-2",
            "model": "gpt-4o",
            "choices": [{
                "message": {"role": "assistant", "content": "The weather in Tokyo is sunny."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 30, "completion_tokens": 8, "total_tokens": 38}
        })))
        .up_to_n_times(1)
        .mount(&server)
        .await;

    let provider = openai_at(server.uri(), "test-key");
    let model = provider.chat("gpt-4o");

    let weather_tool = || {
        Tool::Function(
            FunctionTool::new(
                "get_weather",
                json!({
                    "type": "object",
                    "properties": {"location": {"type": "string"}},
                    "required": ["location"]
                }),
            )
            .with_description("Get weather for a location"),
        )
    };

    // Step 1: first call — model requests a tool call.
    let result1 = generate_text(
        &model,
        vec![ModelMessage::user("What's the weather in Tokyo?")],
        GenerateTextOptions {
            tools: Some(vec![weather_tool()].into()),
            ..Default::default()
        },
    )
    .await
    .expect("first generate_text should succeed");

    assert_eq!(result1.finish_reason(), FinishReasonUnified::ToolCalls);
    assert_eq!(result1.tool_calls().len(), 1);
    assert_eq!(result1.tool_calls()[0].tool_name, "get_weather");
    assert_eq!(result1.tool_calls()[0].input["location"], "Tokyo");
    assert_eq!(result1.tool_calls()[0].tool_call_id, "call_abc");

    // Step 2: user executes the tool, then builds the full conversation:
    //   user → assistant(tool_call) → tool(result)
    let messages = vec![
        ModelMessage::user("What's the weather in Tokyo?"),
        ModelMessage::assistant_parts(vec![AssistantContentPart::tool_call(
            "call_abc",
            "get_weather",
            json!({"location": "Tokyo"}),
        )]),
        ModelMessage::tool(vec![ToolContentPart::tool_result(
            "call_abc",
            "get_weather",
            ToolResultOutput::Json {
                value: json!({"temperature": 22, "condition": "sunny"}),
                provider_options: None,
            },
        )]),
    ];

    // Step 3: second call — model returns final text after the tool result.
    let result2 = generate_text(
        &model,
        messages,
        GenerateTextOptions {
            tools: Some(vec![weather_tool()].into()),
            ..Default::default()
        },
    )
    .await
    .expect("second generate_text should succeed");

    assert_eq!(result2.text(), "The weather in Tokyo is sunny.");
    assert_eq!(result2.finish_reason(), FinishReasonUnified::Stop);
    assert!(result2.tool_calls().is_empty());

    // Step 4: verify the second request carried the full tool round-trip.
    let requests = server
        .received_requests()
        .await
        .expect("requests should be recorded");
    assert_eq!(requests.len(), 2, "expected exactly two requests");
    let body: serde_json::Value =
        serde_json::from_slice(&requests[1].body).expect("second request body is JSON");

    let msgs = body["messages"].as_array().expect("messages is an array");
    // user, assistant(tool_calls), tool(result)
    assert_eq!(msgs.len(), 3, "expected 3 messages in second request");
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[1]["role"], "assistant");
    assert!(
        msgs[1]["tool_calls"].is_array(),
        "assistant message carries tool_calls"
    );
    assert_eq!(msgs[1]["tool_calls"][0]["function"]["name"], "get_weather");
    assert_eq!(msgs[1]["tool_calls"][0]["id"], "call_abc");
    assert_eq!(msgs[2]["role"], "tool");
    assert_eq!(msgs[2]["tool_call_id"], "call_abc");
}

// ─────────────────────────────────────────────────────────────────
// Multi-turn dialog: system + user + assistant + user message sequence
// ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn e2e_openai_multi_turn_dialog() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-m",
            "model": "gpt-4o",
            "choices": [{
                "message": {"role": "assistant", "content": "Tokyo has about 14 million people."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 40, "completion_tokens": 12, "total_tokens": 52}
        })))
        .mount(&server)
        .await;

    let provider = openai_at(server.uri(), "test-key");
    let model = provider.chat("gpt-4o");

    // Full multi-turn conversation:
    //   system → user(q1) → assistant(a1) → user(q2 follow-up)
    let messages = vec![
        ModelMessage::system("You are a helpful geography assistant."),
        ModelMessage::user("What is the capital of Japan?"),
        ModelMessage::assistant("The capital of Japan is Tokyo."),
        ModelMessage::user("And what is its population?"),
    ];

    let result = generate_text(&model, messages, GenerateTextOptions::default())
        .await
        .expect("generate_text should succeed");

    assert_eq!(result.text(), "Tokyo has about 14 million people.");
    assert_eq!(result.finish_reason(), FinishReasonUnified::Stop);

    // Verify the full multi-turn message sequence was sent.
    let requests = server
        .received_requests()
        .await
        .expect("requests should be recorded");
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value =
        serde_json::from_slice(&requests[0].body).expect("request body is JSON");

    let msgs = body["messages"].as_array().expect("messages is an array");
    assert_eq!(
        msgs.len(),
        4,
        "expected 4 messages (system + user + assistant + user)"
    );
    assert_eq!(msgs[0]["role"], "system");
    assert_eq!(msgs[0]["content"], "You are a helpful geography assistant.");
    assert_eq!(msgs[1]["role"], "user");
    assert_eq!(msgs[2]["role"], "assistant");
    assert_eq!(msgs[2]["content"], "The capital of Japan is Tokyo.");
    assert_eq!(msgs[3]["role"], "user");
    assert_eq!(msgs[3]["content"], "And what is its population?");
}

// ─────────────────────────────────────────────────────────────────
// ToolChoice end-to-end: verify tool_choice reaches the provider request
// ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn e2e_openai_tool_choice_required() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-tc",
            "model": "gpt-4o",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_abc",
                        "function": {"name": "get_weather", "arguments": "{\"location\":\"Tokyo\"}"}
                    }]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 10, "total_tokens": 30}
        })))
        .mount(&server)
        .await;

    let provider = openai_at(server.uri(), "test-key");
    let model = provider.chat("gpt-4o");

    let weather_tool = Tool::Function(
        FunctionTool::new(
            "get_weather",
            json!({
                "type": "object",
                "properties": {"location": {"type": "string"}},
                "required": ["location"]
            }),
        )
        .with_description("Get weather for a location"),
    );

    let result = generate_text(
        &model,
        "What's the weather in Tokyo?",
        GenerateTextOptions {
            tools: Some(vec![weather_tool].into()),
            tool_choice: Some(ToolChoice::Required),
            ..Default::default()
        },
    )
    .await
    .expect("generate_text should succeed");

    // Model returned a tool call
    assert_eq!(result.tool_calls().len(), 1);
    assert_eq!(result.tool_calls()[0].tool_name, "get_weather");

    // Verify the request body carries tool_choice: "required"
    let requests = server
        .received_requests()
        .await
        .expect("requests should be recorded");
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value =
        serde_json::from_slice(&requests[0].body).expect("request body is JSON");
    assert_eq!(body["tool_choice"], "required");
    assert!(body["tools"].is_array(), "tools array present in request");
}

// ─────────────────────────────────────────────────────────────────
// Streaming tool calls end-to-end: stream_text with tools → ToolCall/ToolInputDelta parts
// ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn e2e_openai_stream_tool_calls() {
    let server = MockServer::start().await;

    let sse_body = concat!(
        "data: {\"id\":\"1\",\"model\":\"gpt-4o\",\"choices\":[{\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_xyz\",\"type\":\"function\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"\"}}]}}]}\n\n",
        "data: {\"id\":\"1\",\"model\":\"gpt-4o\",\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\\\"location\\\":\\\"Tokyo\\\"}\"}}]}}]}\n\n",
        "data: {\"id\":\"1\",\"model\":\"gpt-4o\",\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let provider = openai_at(server.uri(), "test-key");
    let model = provider.chat("gpt-4o");

    let weather_tool = Tool::Function(
        FunctionTool::new(
            "get_weather",
            json!({
                "type": "object",
                "properties": {"location": {"type": "string"}},
                "required": ["location"]
            }),
        )
        .with_description("Get weather for a location"),
    );

    let result = stream_text(
        &model,
        "What's the weather in Tokyo?",
        GenerateTextOptions {
            tools: Some(vec![weather_tool].into()),
            ..Default::default()
        },
    )
    .await
    .expect("stream_text should succeed");

    let mut stream = result.stream;
    let mut parts = Vec::new();
    while let Some(part) = stream.next().await {
        parts.push(part.expect("stream part should be ok"));
    }

    assert!(!parts.is_empty(), "stream should produce parts");

    // Must contain tool-related parts (not just TextDelta/Finish)
    let has_tool_part = parts.iter().any(|p| {
        matches!(
            p,
            TextStreamPart::ToolCall(_)
                | TextStreamPart::ToolInputStart { .. }
                | TextStreamPart::ToolInputDelta { .. }
                | TextStreamPart::ToolInputEnd { .. }
        )
    });
    assert!(
        has_tool_part,
        "expected a tool-related StreamPart; got: {parts:?}"
    );

    // Must contain a Finish part
    let has_finish = parts
        .iter()
        .any(|p| matches!(p, TextStreamPart::Finish { .. }));
    assert!(has_finish, "expected a Finish StreamPart");

    // If a complete ToolCall part exists, verify its fields
    let tool_call = parts.iter().find_map(|p| match p {
        TextStreamPart::ToolCall(ToolCall {
            tool_name, input, ..
        }) => Some((tool_name, input)),
        _ => None,
    });
    if let Some((tool_name, input)) = tool_call {
        assert_eq!(tool_name, "get_weather");
        assert_eq!(input["location"], "Tokyo");
    }
}

// ─────────────────────────────────────────────────────────────────
// Google (Gemini native protocol) end-to-end
// ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn e2e_google_generate_text() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/models/gemini-2.0-flash:generateContent"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "candidates": [{
                "content": {
                    "parts": [{ "text": "Rust is memory-safe without a GC." }],
                    "role": "model"
                },
                "finishReason": "STOP",
                "index": 0
            }],
            "usageMetadata": {
                "promptTokenCount": 10,
                "candidatesTokenCount": 8,
                "totalTokenCount": 18
            }
        })))
        .mount(&server)
        .await;

    let provider = create_google(GoogleProviderSettings {
        api_key: Some("test-key".to_string()),
        base_url: Some(server.uri()),
        ..Default::default()
    })
    .unwrap();
    let model = provider.chat("gemini-2.0-flash");

    let result = generate_text(&model, "What is Rust?", GenerateTextOptions::default())
        .await
        .expect("generate_text should succeed");

    assert_eq!(result.text(), "Rust is memory-safe without a GC.");
    assert_eq!(result.finish_reason(), FinishReasonUnified::Stop);
    assert_eq!(result.usage().input_tokens, Some(10));
    assert_eq!(result.usage().output_tokens, Some(8));

    // Request body shape: Gemini `contents[].parts[].text`.
    let body = received_json_body(&server).await;
    assert_eq!(body["contents"][0]["role"], "user");
    assert_eq!(body["contents"][0]["parts"][0]["text"], "What is Rust?");
}

#[tokio::test]
async fn e2e_google_stream_text() {
    let server = MockServer::start().await;

    // Gemini SSE: one JSON object per `data:` event, no [DONE] sentinel.
    let sse_body = concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hello\"}],\"role\":\"model\"},\"index\":0}],\"responseId\":\"resp-1\"}\n\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\", World\"}],\"role\":\"model\"},\"index\":0}],\"responseId\":\"resp-1\"}\n\n",
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"!\"}],\"role\":\"model\"},\"finishReason\":\"STOP\",\"index\":0}],\"usageMetadata\":{\"promptTokenCount\":5,\"candidatesTokenCount\":3,\"totalTokenCount\":8},\"responseId\":\"resp-1\"}\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/models/gemini-2.0-flash:streamGenerateContent"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let provider = create_google(GoogleProviderSettings {
        api_key: Some("test-key".to_string()),
        base_url: Some(server.uri()),
        ..Default::default()
    })
    .unwrap();
    let model = provider.chat("gemini-2.0-flash");

    let result = stream_text(
        &model,
        "Say hello",
        GenerateTextOptions {
            include: Some(IncludeOptions {
                request_body: Some(true),
                ..Default::default()
            }),
            ..GenerateTextOptions::default()
        },
    )
    .await
    .expect("stream_text should succeed");

    let request_body = result.request_body.clone();
    let text = result.text().await.expect("should collect text");
    assert_eq!(text, "Hello, World!");

    // Streaming request body shape: same contents[] structure.
    let body = request_body.expect("stream request body should be recorded");
    assert_eq!(body["contents"][0]["role"], "user");
    assert_eq!(body["contents"][0]["parts"][0]["text"], "Say hello");
}

// ─────────────────────────────────────────────────────────────────
// Mistral (OpenAI-compatible variant) end-to-end
// ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn e2e_mistral_generate_text() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "5319bd0299614c679a0068a4f2c8ffd0",
            "object": "chat.completion",
            "created": 1769088720,
            "model": "mistral-small-latest",
            "choices": [{
                "index": 0,
                "finish_reason": "stop",
                "message": {"role": "assistant", "content": "Rust compiles fast."}
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 8, "total_tokens": 18}
        })))
        .mount(&server)
        .await;

    let provider = create_mistral(MistralProviderSettings {
        api_key: Some("test-key".to_string()),
        base_url: Some(server.uri()),
        ..Default::default()
    })
    .expect("valid settings");
    let model = provider.chat("mistral-small-latest");

    let result = generate_text(&model, "What is Rust?", GenerateTextOptions::default())
        .await
        .expect("generate_text should succeed");

    assert_eq!(result.text(), "Rust compiles fast.");
    assert_eq!(result.finish_reason(), FinishReasonUnified::Stop);
    assert_eq!(result.usage().input_tokens, Some(10));
    assert_eq!(result.usage().output_tokens, Some(8));

    // Request body shape: Mistral sends content as a parts array.
    let body = received_json_body(&server).await;
    assert_eq!(body["model"], "mistral-small-latest");
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["messages"][0]["content"][0]["type"], "text");
    assert_eq!(body["messages"][0]["content"][0]["text"], "What is Rust?");
}

#[tokio::test]
async fn e2e_mistral_stream_text() {
    let server = MockServer::start().await;

    let sse_body = concat!(
        "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"model\":\"mistral-small-latest\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"\"}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"model\":\"mistral-small-latest\",\"choices\":[{\"index\":0,\"delta\":{\"content\":[{\"type\":\"text\",\"text\":\"Hello\"}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"model\":\"mistral-small-latest\",\"choices\":[{\"index\":0,\"delta\":{\"content\":[{\"type\":\"text\",\"text\":\" world\"}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"model\":\"mistral-small-latest\",\"choices\":[{\"index\":0,\"delta\":{\"content\":[{\"type\":\"text\",\"text\":\"\"}]},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let provider = create_mistral(MistralProviderSettings {
        api_key: Some("test-key".to_string()),
        base_url: Some(server.uri()),
        ..Default::default()
    })
    .expect("valid settings");
    let model = provider.chat("mistral-small-latest");

    let result = stream_text(
        &model,
        "Say hello",
        GenerateTextOptions {
            include: Some(IncludeOptions {
                request_body: Some(true),
                ..Default::default()
            }),
            ..GenerateTextOptions::default()
        },
    )
    .await
    .expect("stream_text should succeed");

    let request_body = result.request_body.clone();
    let text = result.text().await.expect("should collect text");
    assert_eq!(text, "Hello world");

    // Streaming request body shape: stream=true + the user message.
    let body = request_body.expect("stream request body should be recorded");
    assert_eq!(body["model"], "mistral-small-latest");
    assert_eq!(body["stream"], json!(true));
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["messages"][0]["content"][0]["text"], "Say hello");
}

// ─────────────────────────────────────────────────────────────────
// Cohere (native protocol) end-to-end
// ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn e2e_cohere_generate_text() {
    let server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/chat"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "e7592632-1e3d-424f-b129-bd5f9f980f7b",
            "message": {
                "role": "assistant",
                "content": [{ "type": "text", "text": "Rust is fearless concurrency." }]
            },
            "finish_reason": "COMPLETE",
            "usage": {
                "billed_units": { "input_tokens": 10, "output_tokens": 8 },
                "tokens": { "input_tokens": 12, "output_tokens": 9 }
            }
        })))
        .mount(&server)
        .await;

    let provider = create_cohere(CohereProviderSettings {
        api_key: Some("test-key".to_string()),
        base_url: Some(server.uri()),
        ..Default::default()
    })
    .expect("valid settings");
    let model = provider.chat("command-r-plus");

    let result = generate_text(&model, "What is Rust?", GenerateTextOptions::default())
        .await
        .expect("generate_text should succeed");

    assert_eq!(result.text(), "Rust is fearless concurrency.");
    assert_eq!(result.finish_reason(), FinishReasonUnified::Stop);
    // Cohere maps the `tokens` pair (not `billed_units`) into usage.
    assert_eq!(result.usage().input_tokens, Some(12));
    assert_eq!(result.usage().output_tokens, Some(9));

    // Request body shape: Cohere sends plain-string message content.
    let body = received_json_body(&server).await;
    assert_eq!(body["model"], "command-r-plus");
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["messages"][0]["content"], "What is Rust?");
}

#[tokio::test]
async fn e2e_cohere_stream_text() {
    let server = MockServer::start().await;

    // Cohere SSE: typed `event:` lines + `data:` payloads.
    let sse_body = concat!(
        "event: message-start\n",
        "data: {\"id\":\"321d178c\",\"type\":\"message-start\",\"delta\":{\"message\":{\"role\":\"assistant\",\"content\":[],\"tool_plan\":\"\",\"tool_calls\":[],\"citations\":[]}}}\n\n",
        "event: content-start\n",
        "data: {\"type\":\"content-start\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"type\":\"text\",\"text\":\"\"}}}}\n\n",
        "event: content-delta\n",
        "data: {\"type\":\"content-delta\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"text\":\"Hello\"}}}}\n\n",
        "event: content-delta\n",
        "data: {\"type\":\"content-delta\",\"index\":0,\"delta\":{\"message\":{\"content\":{\"text\":\" world\"}}}}\n\n",
        "event: content-end\n",
        "data: {\"type\":\"content-end\",\"index\":0}\n\n",
        "event: message-end\n",
        "data: {\"type\":\"message-end\",\"delta\":{\"finish_reason\":\"COMPLETE\",\"usage\":{\"billed_units\":{\"input_tokens\":5,\"output_tokens\":2},\"tokens\":{\"input_tokens\":7,\"output_tokens\":3}}}}\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let provider = create_cohere(CohereProviderSettings {
        api_key: Some("test-key".to_string()),
        base_url: Some(server.uri()),
        ..Default::default()
    })
    .expect("valid settings");
    let model = provider.chat("command-r-plus");

    let result = stream_text(
        &model,
        "Say hello",
        GenerateTextOptions {
            include: Some(IncludeOptions {
                request_body: Some(true),
                ..Default::default()
            }),
            ..GenerateTextOptions::default()
        },
    )
    .await
    .expect("stream_text should succeed");

    let request_body = result.request_body.clone();
    let text = result.text().await.expect("should collect text");
    assert_eq!(text, "Hello world");

    // Streaming request body shape: stream=true + plain-string content.
    let body = request_body.expect("stream request body should be recorded");
    assert_eq!(body["model"], "command-r-plus");
    assert_eq!(body["stream"], json!(true));
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["messages"][0]["content"], "Say hello");
}
