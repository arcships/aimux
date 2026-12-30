//! The DeepSeek provider (`aimux_deepseek::deepseek`): `create_deepseek`
//! settings and the recorded cassette replay. The chat
//! model's wire behaviour (ported from the `@ai-sdk/deepseek` tests) is in
//! `src/deepseek/tests/chat/`.

use aimux_provider_utils::test_support::replay;
use futures::StreamExt;
use wiremock::MockServer;

use aimux_deepseek::deepseek::{DeepSeekProvider, DeepSeekProviderSettings, create_deepseek};
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_message::LanguageModelMessage;
use aimux_provider::options::CallOptions;
use aimux_provider::result::GenerateContent;
use aimux_provider::stream_part::StreamPart;

fn deepseek_at(server: &MockServer) -> DeepSeekProvider {
    create_deepseek(DeepSeekProviderSettings {
        base_url: Some(server.uri()),
        api_key: Some("test-api-key".to_string()),
        ..Default::default()
    })
    .unwrap()
}

/// The recorded DeepSeek exchanges (`tests/cassettes/deepseek`) replayed
/// through the package.
#[tokio::test]
async fn recorded_deepseek_cassettes_replay_through_the_package() {
    let server = MockServer::start().await;
    let n =
        replay::mount_cassettes(&server, "../../aimux-providers/tests/cassettes/deepseek").await;
    assert!(n > 0, "no deepseek cassettes");
    let model = deepseek_at(&server).chat("deepseek-chat");

    let options = CallOptions::new(vec![LanguageModelMessage::user_text("Hello")]);
    let result = model
        .do_generate(&options)
        .await
        .expect("do_generate should succeed with cassette replay");
    assert!(result.content.iter().any(|part| {
        matches!(part, GenerateContent::Text { text, .. } if !text.is_empty())
            || matches!(part, GenerateContent::ToolCall(_))
    }));
    assert!(result.usage.input_tokens.total.is_some());

    let result = model
        .do_stream(&options)
        .await
        .expect("do_stream should succeed");
    let mut stream = result.stream;
    let mut finished = false;
    while let Some(part) = stream.next().await {
        if let StreamPart::Finish { .. } = part.expect("stream part") {
            finished = true;
        }
    }
    assert!(finished, "stream should finish");
}
