//! Rust translation of the ElevenLabs speech (TTS) model tests.
//!
//! Source: `reference/ai/packages/elevenlabs/src/elevenlabs-speech-model.test.ts`
//!
//! Each test spins up a `wiremock` mock server, configures a binary audio
//! response, creates an `ElevenLabsSpeechModel` pointing at the mock, calls
//! `do_generate`, and asserts on the request body / URL / result.
//!
//! Note: the TS test mounts at `https://api.elevenlabs.io/v1/text-to-speech/*`.
//! The Rust mock server uses a wildcard path matcher to capture any voice id.

use std::collections::HashMap;

use serde_json::{Value, json};
use wiremock::matchers::{method, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

use aimux_audio::elevenlabs::{ElevenLabsProvider, ElevenLabsProviderSettings, create_elevenlabs};
use aimux_provider::shared::Warning;
use aimux_provider::speech_model::{SpeechCallOptions, SpeechModel};

fn test_provider(
    api_key: &str,
    base_url: impl Into<String>,
    headers: Option<HashMap<String, String>>,
) -> ElevenLabsProvider {
    create_elevenlabs(ElevenLabsProviderSettings {
        api_key: Some(api_key.to_string().into()),
        base_url: Some(base_url.into()),
        headers: headers.map(|headers| {
            headers
                .into_iter()
                .map(|(name, value)| (name, Some(value)))
                .collect()
        }),
        ..Default::default()
    })
    .expect("valid settings")
}

// 鈹€鈹€ helpers 鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€鈹€

fn mock_audio_bytes() -> Vec<u8> {
    vec![0u8; 100]
}

/// Mount a mock binary audio response on the server at `/v1/text-to-speech/{voiceId}`.
async fn mock_audio_response(server: &MockServer, format: &str) {
    Mock::given(method("POST"))
        .and(path_regex(r"^/v1/text-to-speech/.+$"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", format!("audio/{format}"))
                .set_body_bytes(mock_audio_bytes()),
        )
        .mount(server)
        .await;
}

fn speech_options(text: &str) -> SpeechCallOptions {
    SpeechCallOptions::new(text.to_string())
}

// 鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲
// doGenerate
// (elevenlabs-speech-model.test.ts 鈫?describe('doGenerate'))
// 鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲鈺愨晲

/// TS: "should generate speech with required parameters"
/// partial: `should generate speech with required parameters`; full port in src/elevenlabs/tests/speech_model.rs.
#[tokio::test]
async fn should_generate_speech_with_required_parameters() {
    let server = MockServer::start().await;
    mock_audio_response(&server, "mp3").await;

    let provider = test_provider("test-api-key", server.uri(), None);
    let model = provider.speech("eleven_multilingual_v2");

    let mut options = speech_options("Hello, world!");
    options.voice = Some("test-voice-id".to_string());

    model.do_generate(&options).await.unwrap();

    let requests = server.received_requests().await.expect("requests recorded");
    assert_eq!(requests.len(), 1);
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["text"], "Hello, world!");
    assert_eq!(body["model_id"], "eleven_multilingual_v2");

    // Check output_format is in query params.
    let url = &requests[0].url;
    assert!(
        url.as_str().contains("output_format=mp3_44100_128"),
        "expected output_format=mp3_44100_128 in URL, got {url}"
    );
}

/// TS: "should include user-agent header" (elevenlabs-speech-model.test.ts),
/// with the pinned version in place of upstream's mocked `0.0.0-test`; the
/// provider-utils part names the `@ai-sdk/provider-utils` that
/// `@ai-sdk/elevenlabs@3.0.54` depends on.
#[tokio::test]
async fn should_include_user_agent_header() {
    let server = MockServer::start().await;
    mock_audio_response(&server, "mp3").await;
    let provider = test_provider("test-api-key", server.uri(), None);
    let mut options = speech_options("Hello, world!");
    options.voice = Some("test-voice-id".to_string());
    provider
        .speech("eleven_multilingual_v2")
        .do_generate(&options)
        .await
        .unwrap();

    let requests = server.received_requests().await.expect("requests recorded");
    let user_agent = requests[0]
        .headers
        .get("user-agent")
        .expect("a user-agent")
        .to_str()
        .unwrap();
    assert!(
        user_agent.contains("ai-sdk-elevenlabs/3.0.93"),
        "{user_agent}"
    );
    assert!(
        user_agent.contains("ai-sdk-provider-utils/5.0.88"),
        "{user_agent}"
    );
}

/// TS: "should handle custom output format"
/// partial: `should handle custom output format`; full port in src/elevenlabs/tests/speech_model.rs.
#[tokio::test]
async fn should_handle_custom_output_format() {
    let server = MockServer::start().await;
    mock_audio_response(&server, "pcm").await;

    let provider = test_provider("test-api-key", server.uri(), None);
    let model = provider.speech("eleven_multilingual_v2");

    let mut options = speech_options("Hello, world!");
    options.voice = Some("test-voice-id".to_string());
    options.output_format = Some("pcm_44100".to_string());

    model.do_generate(&options).await.unwrap();

    let requests = server.received_requests().await.expect("requests recorded");
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["text"], "Hello, world!");
    assert_eq!(body["model_id"], "eleven_multilingual_v2");

    let url = &requests[0].url;
    assert!(
        url.as_str().contains("output_format=pcm_44100"),
        "expected output_format=pcm_44100 in URL, got {url}"
    );
}

/// TS: "should handle language parameter"
/// partial: `should handle language parameter`; full port in src/elevenlabs/tests/speech_model.rs.
#[tokio::test]
async fn should_handle_language_parameter() {
    let server = MockServer::start().await;
    mock_audio_response(&server, "mp3").await;

    let provider = test_provider("test-api-key", server.uri(), None);
    let model = provider.speech("eleven_multilingual_v2");

    let mut options = speech_options("Hola, mundo!");
    options.voice = Some("test-voice-id".to_string());
    options.language = Some("es".to_string());

    model.do_generate(&options).await.unwrap();

    let requests = server.received_requests().await.expect("requests recorded");
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["text"], "Hola, mundo!");
    assert_eq!(body["model_id"], "eleven_multilingual_v2");
    assert_eq!(body["language_code"], "es");

    let url = &requests[0].url;
    assert!(
        url.as_str().contains("output_format=mp3_44100_128"),
        "expected output_format=mp3_44100_128 in URL, got {url}"
    );
}

/// TS: "should handle speed parameter in voice settings"
/// partial: `should handle speed parameter in voice settings`; full port in src/elevenlabs/tests/speech_model.rs.
#[tokio::test]
async fn should_handle_speed_parameter_in_voice_settings() {
    let server = MockServer::start().await;
    mock_audio_response(&server, "mp3").await;

    let provider = test_provider("test-api-key", server.uri(), None);
    let model = provider.speech("eleven_multilingual_v2");

    let mut options = speech_options("Hello, world!");
    options.voice = Some("test-voice-id".to_string());
    options.speed = Some(1.5);

    model.do_generate(&options).await.unwrap();

    let requests = server.received_requests().await.expect("requests recorded");
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["text"], "Hello, world!");
    assert_eq!(body["model_id"], "eleven_multilingual_v2");
    assert_eq!(body["voice_settings"]["speed"], 1.5);
}

/// TS: "should warn about unsupported instructions parameter"
/// partial: `should warn about unsupported instructions parameter`; full port in src/elevenlabs/tests/speech_model.rs.
#[tokio::test]
async fn should_warn_about_unsupported_instructions_parameter() {
    let server = MockServer::start().await;
    mock_audio_response(&server, "mp3").await;

    let provider = test_provider("test-api-key", server.uri(), None);
    let model = provider.speech("eleven_multilingual_v2");

    let mut options = speech_options("Hello, world!");
    options.voice = Some("test-voice-id".to_string());
    options.instructions = Some("Speak slowly".to_string());

    let result = model.do_generate(&options).await.unwrap();

    assert_eq!(result.warnings.len(), 1);
    match &result.warnings[0] {
        Warning::Unsupported { feature, details } => {
            assert_eq!(feature, "instructions");
            assert!(
                details
                    .as_ref()
                    .unwrap()
                    .contains("do not support instructions")
            );
        }
        other => panic!("expected Unsupported warning, got {other:?}"),
    }
}

/// TS: "should pass provider-specific options"
/// partial: `should pass provider-specific options`; full port in src/elevenlabs/tests/speech_model.rs.
#[tokio::test]
async fn should_pass_provider_specific_options() {
    let server = MockServer::start().await;
    mock_audio_response(&server, "mp3").await;

    let provider = test_provider("test-api-key", server.uri(), None);
    let model = provider.speech("eleven_multilingual_v2");

    let mut options = speech_options("Hello, world!");
    options.voice = Some("test-voice-id".to_string());

    let mut provider_options = aimux_provider::shared::SharedProviderOptions::new();
    provider_options.insert(
        "elevenlabs".to_string(),
        serde_json::from_value(json!({
            "voiceSettings": {
                "stability": 0.5,
                "similarityBoost": 0.75,
            },
            "seed": 123,
        }))
        .unwrap(),
    );
    options.provider_options = Some(provider_options);

    model.do_generate(&options).await.unwrap();

    let requests = server.received_requests().await.expect("requests recorded");
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(body["text"], "Hello, world!");
    assert_eq!(body["model_id"], "eleven_multilingual_v2");
    assert_eq!(body["voice_settings"]["stability"], 0.5);
    assert_eq!(body["voice_settings"]["similarity_boost"], 0.75);
    assert_eq!(body["seed"], 123);

    let url = &requests[0].url;
    assert!(
        url.as_str().contains("output_format=mp3_44100_128"),
        "expected output_format=mp3_44100_128 in URL, got {url}"
    );
}

/// The `xi-api-key` header carries the API key. This test used to stand in
/// for upstream's "should include user-agent header" while the provider sent
/// no user-agent part; that case is `should_include_user_agent_header` below.
#[tokio::test]
async fn should_include_api_key_header() {
    let server = MockServer::start().await;
    mock_audio_response(&server, "mp3").await;

    let provider = test_provider("test-api-key", server.uri(), None);
    let model = provider.speech("eleven_multilingual_v2");

    let mut options = speech_options("Hello, world!");
    options.voice = Some("test-voice-id".to_string());

    model.do_generate(&options).await.unwrap();

    let requests = server.received_requests().await.expect("requests recorded");
    assert_eq!(requests.len(), 1);
    let h = &requests[0].headers;
    assert_eq!(h.get("xi-api-key").unwrap(), "test-api-key");
}

/// `providerOptions.elevenlabs` is parsed against
/// `elevenLabsSpeechModelOptionsSchema` (elevenlabs-speech-model.ts
/// getArgs): a value outside it fails with the upstream message before
/// anything is sent.
#[tokio::test]
async fn should_reject_speech_options_outside_the_schema() {
    let provider = test_provider("test-api-key", "http://127.0.0.1:9", None);
    let model = provider.speech("eleven_multilingual_v2");
    for elevenlabs in [
        json!({ "voiceSettings": { "stability": 1.5 } }),
        json!({ "voiceSettings": { "useSpeakerBoost": "yes" } }),
        json!({ "seed": -1 }),
        json!({ "seed": 4_294_967_296_u64 }),
        json!({ "previousRequestIds": ["a", "b", "c", "d"] }),
        json!({ "pronunciationDictionaryLocators": [{ "versionId": "v1" }] }),
        json!({ "applyTextNormalization": "always" }),
        json!({ "enableLogging": null }),
    ] {
        let mut options = speech_options("Hello, world!");
        options.provider_options =
            Some(serde_json::from_value(json!({ "elevenlabs": elevenlabs })).unwrap());
        let error = model.do_generate(&options).await.unwrap_err();
        let aimux_provider::error::AiMuxError::InvalidArgument { message, cause } = &error else {
            panic!("expected InvalidArgument for {elevenlabs}, got {error:?}");
        };
        assert_eq!(
            message,
            "Invalid argument for parameter providerOptions: invalid elevenlabs provider options",
            "{elevenlabs}"
        );
        assert!(cause.is_some(), "{elevenlabs}");
    }
}

/// An empty `previousText` or `nextText` is not sent (upstream checks them
/// for truthiness in elevenlabs-speech-model.ts getArgs).
#[tokio::test]
async fn should_not_send_an_empty_previous_or_next_text() {
    let server = MockServer::start().await;
    mock_audio_response(&server, "mp3").await;
    let provider = test_provider("test-api-key", server.uri(), None);
    let mut options = speech_options("Hello, world!");
    options.provider_options = Some(
        serde_json::from_value(json!({ "elevenlabs": { "previousText": "", "nextText": "" } }))
            .unwrap(),
    );
    provider
        .speech("eleven_multilingual_v2")
        .do_generate(&options)
        .await
        .unwrap();

    let requests = server.received_requests().await.expect("requests recorded");
    let body: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert!(body.get("previous_text").is_none(), "{body}");
    assert!(body.get("next_text").is_none(), "{body}");
}

/// An empty `language` or `languageCode` is not sent, and an empty
/// `language` leaves room for `languageCode` (upstream checks both for
/// truthiness in elevenlabs-speech-model.ts getArgs).
#[tokio::test]
async fn should_not_send_an_empty_language() {
    let server = MockServer::start().await;
    mock_audio_response(&server, "mp3").await;
    let provider = test_provider("test-api-key", server.uri(), None);
    let model = provider.speech("eleven_multilingual_v2");

    let mut options = speech_options("Hello, world!");
    options.language = Some(String::new());
    options.provider_options =
        Some(serde_json::from_value(json!({ "elevenlabs": { "languageCode": "" } })).unwrap());
    model.do_generate(&options).await.unwrap();

    options.provider_options =
        Some(serde_json::from_value(json!({ "elevenlabs": { "languageCode": "fr" } })).unwrap());
    model.do_generate(&options).await.unwrap();

    let requests = server.received_requests().await.expect("requests recorded");
    let first: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert!(first.get("language_code").is_none(), "{first}");
    let second: Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(second["language_code"], "fr");
}
