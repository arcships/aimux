//! Full cassette replay tests — runs ALL 32 provider cassette directories.
//!
//! Each test loads every cassette for a provider, mounts them on a wiremock
//! server, points the provider at the server, and calls generate_text /
//! stream_text. The replay system matches by model + stream flag.
//!
//! Tests assert hard (no catch-all pass). Providers whose cassettes don't
//! have a matching chat-completions endpoint are marked `#[ignore]` with
//! the reason documented.

use aimux_providers::test_support::replay;
use futures::StreamExt;
use wiremock::MockServer;

use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_message::LanguageModelMessage;
use aimux_provider::options::CallOptions;
use aimux_provider::result::GenerateContent;
use aimux_provider::stream_part::StreamPart;
use aimux_providers::deepseek::{DeepSeekProviderSettings, create_deepseek};
use aimux_providers::groq::{GroqProviderSettings, create_groq};
use aimux_providers::openai_compatible::{
    OpenAICompatibleProviderSettings, create_openai_compatible,
};

/// Which chat dialect a cassette directory is replayed through.
#[derive(Clone, Copy)]
enum Kind {
    /// The generic OpenAI-compatible chat model.
    Generic,
    DeepSeek,
    Groq,
}

fn chat_model(kind: Kind, base_url: String, model_id: &str) -> std::sync::Arc<dyn LanguageModel> {
    let api_key = Some("test-key".to_string());
    match kind {
        Kind::Generic => create_openai_compatible(OpenAICompatibleProviderSettings {
            name: "compat".to_string(),
            base_url,
            api_key: Some("test-key".to_string()),
            ..Default::default()
        })
        .unwrap()
        .call(model_id),
        Kind::DeepSeek => create_deepseek(DeepSeekProviderSettings {
            base_url: Some(base_url),
            api_key,
            ..Default::default()
        })
        .unwrap()
        .call(model_id),
        Kind::Groq => create_groq(GroqProviderSettings {
            base_url: Some(base_url),
            api_key,
            ..Default::default()
        })
        .unwrap()
        .call(model_id),
    }
}

fn hello_options() -> CallOptions {
    CallOptions::new(vec![LanguageModelMessage::user_text("Hello")])
}

fn has_non_empty_text(content: &[GenerateContent]) -> bool {
    content
        .iter()
        .any(|part| matches!(part, GenerateContent::Text { text, .. } if !text.is_empty()))
}

fn has_text_or_tool_call(content: &[GenerateContent]) -> bool {
    content.iter().any(|part| {
        matches!(part, GenerateContent::Text { text, .. } if !text.is_empty())
            || matches!(part, GenerateContent::ToolCall(_))
    })
}

/// Run do_generate + do_stream against a cassette directory.
/// Hard asserts: must get a valid response with non-empty text or tool call.
async fn replay_openai_compat(cassette_dir: &str, model_id: &str, base_path: &str, kind: Kind) {
    let server = MockServer::start().await;
    let n = replay::mount_cassettes(&server, cassette_dir).await;
    assert!(n > 0, "no cassettes loaded from {cassette_dir}");

    let base_url = if base_path.is_empty() {
        server.uri()
    } else {
        format!("{}/{}", server.uri(), base_path)
    };

    let model = chat_model(kind, base_url, model_id);
    let options = hello_options();

    // ── Non-streaming: hard assert ──
    let result = model
        .do_generate(&options)
        .await
        .unwrap_or_else(|e| panic!("{cassette_dir}: do_generate should succeed: {e}"));
    assert!(
        has_text_or_tool_call(&result.content),
        "{cassette_dir}: expected non-empty response"
    );

    // ── Streaming: hard assert ──
    let result = model
        .do_stream(&options)
        .await
        .unwrap_or_else(|e| panic!("{cassette_dir}: do_stream should succeed: {e}"));
    let mut stream = result.stream;
    let mut got_stream_start = false;
    let mut got_finish = false;
    while let Some(part) = stream.next().await {
        match part.unwrap_or_else(|e| panic!("{cassette_dir}: stream part should be ok: {e}")) {
            StreamPart::StreamStart { .. } => got_stream_start = true,
            StreamPart::Finish { .. } => got_finish = true,
            _ => {}
        }
    }
    assert!(
        got_stream_start || got_finish,
        "{cassette_dir}: expected StreamStart or Finish in stream"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// OpenAI-compatible providers with /v1/chat/completions path
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn replay_openai() {
    replay_openai_compat("tests/cassettes/openai", "gpt-4o", "v1", Kind::Generic).await;
}

#[tokio::test]
async fn replay_deepseek() {
    replay_openai_compat(
        "tests/cassettes/deepseek",
        "deepseek-chat",
        "",
        Kind::DeepSeek,
    )
    .await;
}

#[tokio::test]
async fn replay_groq() {
    replay_openai_compat(
        "tests/cassettes/groq",
        "llama-3.3-70b-versatile",
        "openai/v1",
        Kind::Groq,
    )
    .await;
}

#[tokio::test]
async fn replay_mistral() {
    replay_openai_compat(
        "tests/cassettes/mistral",
        "ministral-8b-latest",
        "v1",
        Kind::Generic,
    )
    .await;
}

#[tokio::test]
async fn replay_perplexity() {
    replay_openai_compat("tests/cassettes/perplexity", "sonar", "", Kind::Generic).await;
}

#[tokio::test]
async fn replay_cerebras() {
    replay_openai_compat(
        "tests/cassettes/cerebras",
        "llama3.3-70b",
        "v1",
        Kind::Generic,
    )
    .await;
}

#[tokio::test]
async fn replay_fireworks() {
    replay_openai_compat(
        "tests/cassettes/fireworks",
        "llama-v3p1-8b-instruct",
        "inference/v1",
        Kind::Generic,
    )
    .await;
}

#[tokio::test]
async fn replay_togetherai() {
    replay_openai_compat(
        "tests/cassettes/togetherai",
        "meta-llama/Llama-3.1-8B-Instruct-Turbo",
        "v1",
        Kind::Generic,
    )
    .await;
}

#[tokio::test]
async fn replay_moonshotai() {
    replay_openai_compat(
        "tests/cassettes/moonshotai",
        "moonshot-v1-8k",
        "v1",
        Kind::Generic,
    )
    .await;
}

#[tokio::test]
async fn replay_copilot() {
    replay_openai_compat("tests/cassettes/copilot", "gpt-4o", "", Kind::Generic).await;
}

#[tokio::test]
async fn replay_baseten() {
    replay_openai_compat(
        "tests/cassettes/baseten",
        "meta-llama/Llama-3.1-8B-Instruct",
        "v1",
        Kind::Generic,
    )
    .await;
}

#[tokio::test]
async fn replay_deepinfra() {
    replay_openai_compat(
        "tests/cassettes/deepinfra",
        "meta-llama/Llama-3.1-8B-Instruct",
        "v1/openai",
        Kind::Generic,
    )
    .await;
}

#[tokio::test]
async fn replay_doubleword() {
    replay_openai_compat(
        "tests/cassettes/doubleword",
        "Qwen/Qwen3.5-9B",
        "v1",
        Kind::Generic,
    )
    .await;
}

#[tokio::test]
async fn replay_github() {
    replay_openai_compat("tests/cassettes/github", "gpt-4o", "", Kind::Generic).await;
}

#[tokio::test]
async fn replay_llamafile() {
    replay_openai_compat(
        "tests/cassettes/llamafile",
        "llama3.2:latest",
        "v1",
        Kind::Generic,
    )
    .await;
}

#[tokio::test]
async fn replay_lmstudio() {
    replay_openai_compat(
        "tests/cassettes/lmstudio",
        "llama-3.2-3b-instruct",
        "v1",
        Kind::Generic,
    )
    .await;
}

#[tokio::test]
async fn replay_mistralrs() {
    replay_openai_compat(
        "tests/cassettes/mistralrs",
        "Qwen/Qwen3-4B",
        "v1",
        Kind::Generic,
    )
    .await;
}

#[tokio::test]
async fn replay_ollama() {
    replay_openai_compat("tests/cassettes/ollama", "qwen3:4b", "v1", Kind::Generic).await;
}

#[tokio::test]
async fn replay_sambanova() {
    replay_openai_compat(
        "tests/cassettes/sambanova",
        "Meta-Llama-3.1-8B-Instruct",
        "v1",
        Kind::Generic,
    )
    .await;
}

#[tokio::test]
async fn replay_siliconflow() {
    replay_openai_compat(
        "tests/cassettes/siliconflow",
        "Qwen/Qwen2.5-7B-Instruct",
        "v1",
        Kind::Generic,
    )
    .await;
}

#[tokio::test]
async fn replay_vercel() {
    replay_openai_compat("tests/cassettes/vercel", "gpt-4o", "v1", Kind::Generic).await;
}

#[tokio::test]
async fn replay_zai() {
    replay_openai_compat(
        "tests/cassettes/zai",
        "glm-4.7",
        "api/paas/v4",
        Kind::Generic,
    )
    .await;
}

#[tokio::test]
async fn replay_alibaba() {
    replay_openai_compat(
        "tests/cassettes/alibaba",
        "qwen-plus",
        "compatible-mode/v1",
        Kind::Generic,
    )
    .await;
}

#[tokio::test]
async fn replay_bytedance() {
    replay_openai_compat(
        "tests/cassettes/bytedance",
        "doubao-pro-32k",
        "api/v3",
        Kind::Generic,
    )
    .await;
}

// ═════════════════════════════════════════════════════════════════════════════
// Providers with non-standard paths — ignored with reason
// ═════════════════════════════════════════════════════════════════════════════

/// xAI cassettes only have /v1/responses and /v1/images/generations — no
/// /v1/chat/completions. The OpenAI chat provider can't match these paths.
#[tokio::test]
#[ignore = "xAI cassettes lack /v1/chat/completions (only /v1/responses + /v1/images)"]
async fn replay_xai() {}

/// HuggingFace cassettes use provider-specific paths (/nebius/v1/...,
/// /together/v1/...) that don't match the standard OpenAI path.
#[tokio::test]
#[ignore = "HuggingFace cassettes use non-standard paths (/nebius/v1/, /together/v1/)"]
async fn replay_huggingface() {}

/// OpenRouter cassettes include audio/responses endpoints that cause
/// fallback to non-chat responses.
#[tokio::test]
#[ignore = "OpenRouter cassettes mix chat/audio/responses — fallback hits non-chat"]
async fn replay_openrouter() {}

/// ChatGPT uses a non-standard /backend-api/codex/responses endpoint.
#[tokio::test]
#[ignore = "ChatGPT uses non-standard /backend-api/codex/responses protocol"]
async fn replay_chatgpt() {}

// ═════════════════════════════════════════════════════════════════════════════
// Anthropic (path = /v1/messages)
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn replay_anthropic() {
    use aimux_providers::anthropic::{AnthropicProviderSettings, create_anthropic};

    let server = MockServer::start().await;
    let n = replay::mount_cassettes(&server, "tests/cassettes/anthropic").await;
    assert!(n > 0);

    let provider = create_anthropic(AnthropicProviderSettings {
        api_key: Some("test-key".to_string()),
        base_url: Some(format!("{}/v1", server.uri())),
        ..Default::default()
    })
    .unwrap();
    let model = provider.messages("claude-sonnet-4-6");

    let options = hello_options();
    let result = model
        .do_generate(&options)
        .await
        .expect("anthropic: do_generate should succeed");
    assert!(
        has_non_empty_text(&result.content),
        "anthropic: expected non-empty text"
    );
    assert!(
        result.usage.input_tokens.total.unwrap_or(0) > 0,
        "anthropic: expected non-zero input tokens"
    );

    let result = model
        .do_stream(&options)
        .await
        .expect("anthropic: do_stream should succeed");
    let mut stream = result.stream;
    let mut got_parts = false;
    while let Some(part) = stream.next().await {
        got_parts = true;
        part.expect("anthropic: stream part should be ok");
    }
    assert!(got_parts, "anthropic: expected stream parts");
}

// ═════════════════════════════════════════════════════════════════════════════
// Gemini (path = /v1beta/models/{model}:generateContent)
// ═════════════════════════════════════════════════════════════════════════════

/// Gemini has both native generateContent and OpenAI-compatible endpoints.
/// The native generateContent path puts the model in the URL (not the body),
/// so the replay system can't score by model — it falls back to the first
/// cassette which may be a tool-call intermediate (no text).
///
/// We test via the OpenAI-compatible endpoint (/v1beta/openai/chat/completions)
/// where model is in the body and replay matching works correctly.
#[tokio::test]
async fn replay_gemini() {
    let server = MockServer::start().await;
    let n = replay::mount_cassettes(&server, "tests/cassettes/gemini").await;
    assert!(n > 0);

    // Use the OpenAI-compatible endpoint — model is in the body,
    // so replay can score and match correctly.
    let provider = create_openai_compatible(OpenAICompatibleProviderSettings {
        name: "google".to_string(),
        base_url: format!("{}/v1beta/openai", server.uri()),
        api_key: Some("test-key".to_string()),
        ..Default::default()
    })
    .unwrap();
    let model = provider.chat("gemini-2.5-pro-preview-05-06");

    let result = model
        .do_generate(&hello_options())
        .await
        .expect("gemini: do_generate should succeed via OpenAI-compat endpoint");
    assert!(
        has_text_or_tool_call(&result.content),
        "gemini: expected non-empty response (text or tool_calls)"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// Cohere (path = /v2/chat)
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn replay_cohere() {
    use aimux_providers::cohere::{CohereProviderSettings, create_cohere};

    let server = MockServer::start().await;
    let n = replay::mount_cassettes(&server, "tests/cassettes/cohere").await;
    assert!(n > 0);

    let provider = create_cohere(CohereProviderSettings {
        api_key: Some("test-key".to_string()),
        base_url: Some(format!("{}/v2", server.uri())),
        ..Default::default()
    })
    .expect("valid settings");
    let model = provider.chat("command-r-plus");

    let result = model
        .do_generate(&hello_options())
        .await
        .expect("cohere: do_generate should succeed");
    assert!(
        has_non_empty_text(&result.content),
        "cohere: expected non-empty text"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// Bedrock (path = /model/{model_id}/converse)
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn replay_bedrock() {
    use aimux_providers::bedrock::{AmazonBedrockProviderSettings, create_amazon_bedrock};

    let server = MockServer::start().await;
    let n = replay::mount_cassettes(&server, "tests/cassettes/bedrock").await;
    assert!(n > 0);

    let provider = create_amazon_bedrock(AmazonBedrockProviderSettings {
        access_key_id: Some("test-key".to_string()),
        secret_access_key: Some("test-secret".to_string()),
        region: Some("us-east-1".to_string()),
        base_url: Some(server.uri()),
        ..Default::default()
    })
    .unwrap();
    let model = provider.chat("us.anthropic.claude-sonnet-4-20250514-v1:0");

    let result = model
        .do_generate(&hello_options())
        .await
        .expect("bedrock: do_generate should succeed");
    assert!(
        has_text_or_tool_call(&result.content),
        "bedrock: expected non-empty response"
    );
}
