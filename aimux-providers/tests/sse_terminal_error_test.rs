//! Integration checks for aimux's strict UTF-8 decoding (unlike upstream's
//! lossy decoder): a terminal byte error must stay terminal through the
//! response handler and provider, without a successful finish or tool flush.

use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_message::LanguageModelMessage;
use aimux_provider::options::CallOptions;
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::FinishReasonUnified;
use aimux_providers::deepseek::{DeepSeekProviderSettings, create_deepseek};
use aimux_providers::groq::{GroqProviderSettings, create_groq};
use aimux_providers::mistral::{MistralProviderSettings, create_mistral};
use aimux_providers::openai_compatible::{
    OpenAICompatibleProviderSettings, create_openai_compatible,
};
use aimux_providers::{OpenAIProviderSettings, create_openai};
use futures::StreamExt;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn corrupted_stream(prefix: Value) -> Vec<Result<StreamPart, AiMuxError>> {
    let server = MockServer::start().await;
    let suffix = json!({
        "choices": [{"delta": {"content": "world"}, "finish_reason": "stop"}]
    });
    let mut body = format!("data: {prefix}\n\n").into_bytes();
    body.extend_from_slice(b"data: \xff\n\n");
    body.extend_from_slice(format!("data: {suffix}\n\ndata: [DONE]\n\n").as_bytes());
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_bytes(body),
        )
        .mount(&server)
        .await;
    let provider = create_openai(OpenAIProviderSettings {
        api_key: Some("test-key".into()),
        base_url: Some(server.uri()),
        ..Default::default()
    })
    .unwrap();
    provider
        .chat("gpt-4o")
        .do_stream(&CallOptions::new(vec![]))
        .await
        .expect("the first event is valid")
        .stream
        .collect()
        .await
}

fn assert_terminal_decode_error(parts: &[Result<StreamPart, AiMuxError>]) {
    let errors: Vec<_> = parts
        .iter()
        .filter_map(|part| match part {
            Ok(StreamPart::Error { error }) => Some(error),
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 1);
    assert!(matches!(errors[0], AiMuxError::ApiCall(_)));
    assert!(!errors[0].is_recoverable_stream_error());
    assert!(!errors[0].is_retryable());
    assert!(matches!(parts.last(), Some(Ok(StreamPart::Error { .. }))));
    assert!(parts.iter().all(Result::is_ok));
    assert!(
        !parts
            .iter()
            .any(|part| matches!(part, Ok(StreamPart::Finish { .. })))
    );
}

#[tokio::test]
async fn invalid_utf8_after_text_does_not_emit_a_successful_finish() {
    let parts = corrupted_stream(json!({
        "choices": [{"delta": {"content": "hello "}}]
    }))
    .await;
    let text: String = parts
        .iter()
        .filter_map(|part| match part {
            Ok(StreamPart::TextDelta { delta, .. }) => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "hello ");
    assert_terminal_decode_error(&parts);
}

#[tokio::test]
async fn invalid_utf8_does_not_finalize_an_incomplete_tool_call() {
    let parts = corrupted_stream(json!({
        "choices": [{"delta": {"tool_calls": [{
            "index": 0,
            "id": "call-1",
            "type": "function",
            "function": {"name": "lookup", "arguments": "{"}
        }]}}]
    }))
    .await;
    assert!(
        parts
            .iter()
            .any(|part| matches!(part, Ok(StreamPart::ToolInputStart { .. })))
    );
    assert!(!parts.iter().any(|part| matches!(
        part,
        Ok(StreamPart::ToolCall { .. } | StreamPart::ToolInputEnd { .. })
    )));
    assert_terminal_decode_error(&parts);
}

async fn mount_sse(server: &MockServer, endpoint: &str, body: Vec<u8>) {
    Mock::given(method("POST"))
        .and(path(endpoint))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_bytes(body),
        )
        .mount(server)
        .await;
}

fn chat_models(server_uri: &str) -> Vec<(&'static str, Box<dyn LanguageModel>)> {
    let openai = create_openai(OpenAIProviderSettings {
        api_key: Some("test-key".into()),
        base_url: Some(server_uri.into()),
        ..Default::default()
    })
    .unwrap();
    let compat = create_openai_compatible(OpenAICompatibleProviderSettings {
        name: "test-compat".into(),
        api_key: Some("test-key".into()),
        base_url: server_uri.into(),
        ..Default::default()
    })
    .unwrap();
    let deepseek = create_deepseek(DeepSeekProviderSettings {
        api_key: Some("test-key".into()),
        base_url: Some(server_uri.into()),
        ..Default::default()
    })
    .unwrap();
    let groq = create_groq(GroqProviderSettings {
        api_key: Some("test-key".into()),
        base_url: Some(server_uri.into()),
        ..Default::default()
    })
    .unwrap();
    let mistral = create_mistral(MistralProviderSettings {
        api_key: Some("test-key".into()),
        base_url: Some(server_uri.into()),
        ..Default::default()
    })
    .unwrap();
    vec![
        ("openai", Box::new(openai.chat("gpt-4o"))),
        ("openai_compatible", Box::new(compat.chat("compat-model"))),
        ("deepseek", Box::new(deepseek.chat("deepseek-chat"))),
        ("groq", Box::new(groq.chat("llama-3.3-70b-versatile"))),
        ("mistral", Box::new(mistral.chat("mistral-large-latest"))),
    ]
}

#[tokio::test]
async fn invalid_utf8_terminates_openai_compatible_and_mistral_without_flushing() {
    let tool_prefix = json!({
        "id": "chatcmpl-1",
        "object": "chat.completion.chunk",
        "created": 1,
        "model": "test-model",
        "choices": [{"index": 0, "delta": {"tool_calls": [{
            "index": 0,
            "id": "call-1",
            "type": "function",
            "function": {"name": "lookup", "arguments": "{"}
        }]}}]
    });
    let suffix = json!({
        "id": "chatcmpl-1",
        "object": "chat.completion.chunk",
        "created": 1,
        "model": "test-model",
        "choices": [{"index": 0, "delta": {"content": "world"}, "finish_reason": "stop"}]
    });
    let mut chat_body = format!("data: {tool_prefix}\n\n").into_bytes();
    chat_body.extend_from_slice(b"data: \xff\n\n");
    chat_body.extend_from_slice(format!("data: {suffix}\n\ndata: [DONE]\n\n").as_bytes());

    let server = MockServer::start().await;
    mount_sse(&server, "/chat/completions", chat_body).await;

    let compat = create_openai_compatible(OpenAICompatibleProviderSettings {
        name: "test-compat".into(),
        api_key: Some("test-key".into()),
        base_url: server.uri(),
        ..Default::default()
    })
    .unwrap();
    let mistral = create_mistral(MistralProviderSettings {
        api_key: Some("test-key".into()),
        base_url: Some(server.uri()),
        ..Default::default()
    })
    .unwrap();

    for (name, model) in [
        (
            "openai_compatible",
            Box::new(compat.chat("compat-model")) as Box<dyn LanguageModel>,
        ),
        (
            "mistral",
            Box::new(mistral.chat("mistral-large-latest")) as Box<dyn LanguageModel>,
        ),
    ] {
        let parts: Vec<_> = model
            .do_stream(&CallOptions::new(vec![]))
            .await
            .expect(name)
            .stream
            .collect()
            .await;
        assert!(
            parts
                .iter()
                .any(|part| matches!(part, Ok(StreamPart::ToolInputStart { .. }))),
            "{name}: {parts:?}"
        );
        assert!(
            !parts.iter().any(|part| matches!(
                part,
                Ok(StreamPart::ToolCall { .. } | StreamPart::ToolInputEnd { .. })
            )),
            "{name}: {parts:?}"
        );
        assert_terminal_decode_error(&parts);
    }

    // OpenAI-compatible completion model must also terminate immediately without Finish.
    let comp_server = MockServer::start().await;
    let mut comp_body =
        b"data: {\"id\":\"cmpl-1\",\"choices\":[{\"index\":0,\"text\":\"hello\"}]}\n\n".to_vec();
    comp_body.extend_from_slice(b"data: \xff\n\n");
    comp_body.extend_from_slice(
        b"data: {\"id\":\"cmpl-1\",\"choices\":[{\"index\":0,\"text\":\" world\",\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
    );
    mount_sse(&comp_server, "/completions", comp_body).await;
    let comp_provider = create_openai_compatible(OpenAICompatibleProviderSettings {
        name: "test-compat".into(),
        api_key: Some("test-key".into()),
        base_url: comp_server.uri(),
        ..Default::default()
    })
    .unwrap();
    let comp_parts: Vec<_> = comp_provider
        .completion("compat-comp")
        .do_stream(&CallOptions::new(vec![LanguageModelMessage::user_text(
            "Hello",
        )]))
        .await
        .expect("completion stream starts")
        .stream
        .collect()
        .await;
    let comp_text: String = comp_parts
        .iter()
        .filter_map(|part| match part {
            Ok(StreamPart::TextDelta { delta, .. }) => Some(delta.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(comp_text, "hello");
    assert_terminal_decode_error(&comp_parts);
}

#[tokio::test]
async fn strict_stream_missing_finish_reason_is_unified_across_openai_style_chat_models() {
    let text_chunk = concat!(
        "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,",
        "\"model\":\"test-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Hello\"},\"finish_reason\":null}]}\n\n"
    );
    let strict_options = CallOptions {
        strict_stream: Some(true),
        ..CallOptions::new(vec![LanguageModelMessage::user_text("Hello")])
    };

    // 1. Clean [DONE] with text and no finish_reason recovers to Interrupted on all 5 chat models.
    let done_server = MockServer::start().await;
    mount_sse(
        &done_server,
        "/chat/completions",
        format!("{text_chunk}data: [DONE]\n\n").into_bytes(),
    )
    .await;
    for (name, model) in chat_models(&done_server.uri()) {
        let parts: Vec<_> = model
            .do_stream(&strict_options)
            .await
            .expect(name)
            .stream
            .collect()
            .await;
        assert!(
            parts
                .iter()
                .all(|part| !matches!(part, Err(_) | Ok(StreamPart::Error { .. }))),
            "{name}: {parts:?}"
        );
        let text: String = parts
            .iter()
            .filter_map(|part| match part {
                Ok(StreamPart::TextDelta { delta, .. }) => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Hello", "{name}");
        assert!(
            matches!(
                parts.last(),
                Some(Ok(StreamPart::Finish { finish_reason, .. }))
                    if finish_reason.unified == FinishReasonUnified::Interrupted
            ),
            "{name}: {parts:?}"
        );
    }

    // 2. Bare EOF without [DONE] fails on all 5 chat models.
    let eof_server = MockServer::start().await;
    mount_sse(
        &eof_server,
        "/chat/completions",
        text_chunk.as_bytes().to_vec(),
    )
    .await;
    for (name, model) in chat_models(&eof_server.uri()) {
        let parts: Vec<_> = model
            .do_stream(&strict_options)
            .await
            .expect(name)
            .stream
            .collect()
            .await;
        let Some(Err(AiMuxError::Other { message, .. })) = parts.last() else {
            panic!("{name}: expected strict failure, got {parts:?}");
        };
        assert_eq!(
            message, "Strict stream: the stream ended without a finish_reason or [DONE]",
            "{name}"
        );
    }

    // 3. Truncated trailing SSE frame fails specifically as mid-SSE-frame on all 5 chat models.
    let truncated_server = MockServer::start().await;
    mount_sse(
        &truncated_server,
        "/chat/completions",
        format!("{text_chunk}data: {{\"choices\":[{{\"delta\":{{\"content\":\"cut").into_bytes(),
    )
    .await;
    for (name, model) in chat_models(&truncated_server.uri()) {
        let parts: Vec<_> = model
            .do_stream(&strict_options)
            .await
            .expect(name)
            .stream
            .collect()
            .await;
        let Some(Err(AiMuxError::Other { message, .. })) = parts.last() else {
            panic!("{name}: expected strict failure, got {parts:?}");
        };
        assert_eq!(
            message, "Strict stream: the stream ended mid-SSE-frame without a finish_reason",
            "{name}"
        );
    }

    // 4. Tool call + [DONE] without finish_reason fails and drops the tool call on all 5 chat models.
    let tool_server = MockServer::start().await;
    let tool_body = concat!(
        "data: {\"id\":\"chatcmpl-1\",\"object\":\"chat.completion.chunk\",\"created\":1,",
        "\"model\":\"test-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[",
        "{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"weather\",\"arguments\":\"{\\\"city\\\":\\\"Rome\\\"}\"}}",
        "]},\"finish_reason\":null}]}\n\n",
        "data: [DONE]\n\n"
    );
    mount_sse(
        &tool_server,
        "/chat/completions",
        tool_body.as_bytes().to_vec(),
    )
    .await;
    for (name, model) in chat_models(&tool_server.uri()) {
        let parts: Vec<_> = model
            .do_stream(&strict_options)
            .await
            .expect(name)
            .stream
            .collect()
            .await;
        assert!(
            !parts
                .iter()
                .any(|part| matches!(part, Ok(StreamPart::ToolCall(_)))),
            "{name}: {parts:?}"
        );
        let Some(Err(AiMuxError::Other { message, .. })) = parts.last() else {
            panic!("{name}: expected strict failure, got {parts:?}");
        };
        assert_eq!(
            message, "Strict stream: the stream ended without a finish_reason",
            "{name}"
        );
    }
}
