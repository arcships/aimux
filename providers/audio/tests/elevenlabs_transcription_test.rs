//! Rust translation of the ElevenLabs transcription model tests.
//! Source: `reference/ai/packages/elevenlabs/src/elevenlabs-transcription-model.test.ts`

use std::collections::HashMap;

use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use aimux_audio::elevenlabs::{ElevenLabsProvider, ElevenLabsProviderSettings, create_elevenlabs};
use aimux_provider::transcription_model::{
    AudioInput, TranscriptionCallOptions, TranscriptionModel,
};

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

fn mock_audio() -> Vec<u8> {
    vec![1u8, 2, 3]
}
fn options(audio: Vec<u8>, mt: &str) -> TranscriptionCallOptions {
    TranscriptionCallOptions::new(AudioInput::Binary(audio), mt)
}

fn fixture_response() -> Value {
    json!({
        "language_code": "eng",
        "language_probability": 0.99,
        "text": "Hello from ElevenLabs.",
        "words": [
            {"text": "Hello", "type": "word", "start": 0.0, "end": 1.0},
            {"text": " from ElevenLabs.", "type": "word", "start": 1.0, "end": 2.5}
        ]
    })
}

async fn mock_response(server: &MockServer, body: &Value, headers: &[(&str, &str)]) {
    let mut t = ResponseTemplate::new(200)
        .insert_header("content-type", "application/json")
        .set_body_json(body.clone());
    for (k, v) in headers {
        t = t.insert_header(*k, *v);
    }
    Mock::given(method("POST"))
        .and(path("/v1/speech-to-text"))
        .respond_with(t)
        .mount(server)
        .await;
}

fn parse_multipart(body: &[u8]) -> HashMap<String, String> {
    let s = String::from_utf8_lossy(body);
    let mut form = HashMap::new();
    let boundary = s.lines().next().unwrap_or("").trim_start_matches('-');
    if boundary.is_empty() {
        return form;
    }
    for part in s.split(boundary) {
        let part = part.trim_matches(|c| c == '\r' || c == '\n' || c == '-');
        if part.is_empty() || part == "--" {
            continue;
        }
        if let Some(hd) = part.find("\r\n\r\n") {
            let headers = &part[..hd];
            let value = &part[hd + 4..];
            if let Some(ns) = headers.find("name=\"") {
                let ns = ns + 6;
                if let Some(ne) = headers[ns..].find('"') {
                    let name = &headers[ns..ns + ne];
                    form.insert(name.to_string(), value.trim_end_matches('\r').to_string());
                }
            }
        }
    }
    form
}

/// partial: `should pass the model`; full port in src/elevenlabs/tests/transcription_model.rs.
#[tokio::test]
async fn should_pass_model_id() {
    let server = MockServer::start().await;
    mock_response(&server, &fixture_response(), &[]).await;

    let provider = test_provider("test-api-key", server.uri(), None);
    let model = provider.transcription("scribe_v1");

    model
        .do_generate(&options(mock_audio(), "audio/wav"))
        .await
        .unwrap();

    let requests = server.received_requests().await.unwrap();
    let form = parse_multipart(&requests[0].body);
    assert_eq!(form.get("model_id").unwrap(), "scribe_v1");
    assert_eq!(form.get("diarize").unwrap(), "true");
}

/// partial: `should pass headers`; full port in src/elevenlabs/tests/transcription_model.rs.
#[tokio::test]
async fn should_pass_headers() {
    let server = MockServer::start().await;
    mock_response(&server, &fixture_response(), &[]).await;

    let mut ph = HashMap::new();
    ph.insert(
        "Custom-Provider-Header".to_string(),
        "provider-header-value".to_string(),
    );
    let provider = test_provider("test-api-key", server.uri(), Some(ph));
    let model = provider.transcription("scribe_v1");

    let mut opts = options(mock_audio(), "audio/wav");
    let mut rh = HashMap::new();
    rh.insert(
        "Custom-Request-Header".to_string(),
        "request-header-value".to_string(),
    );
    opts.headers = Some(rh);

    model.do_generate(&opts).await.unwrap();

    let requests = server.received_requests().await.unwrap();
    let h = &requests[0].headers;
    assert_eq!(h.get("xi-api-key").unwrap(), "test-api-key");
    assert_eq!(
        h.get("custom-provider-header").unwrap(),
        "provider-header-value"
    );
    assert_eq!(
        h.get("custom-request-header").unwrap(),
        "request-header-value"
    );
}

/// partial: `should extract the transcription text`; full port in src/elevenlabs/tests/transcription_model.rs.
#[tokio::test]
async fn should_extract_text() {
    let server = MockServer::start().await;
    mock_response(&server, &fixture_response(), &[]).await;

    let provider = test_provider("test-api-key", server.uri(), None);
    let model = provider.transcription("scribe_v1");

    let result = model
        .do_generate(&options(mock_audio(), "audio/wav"))
        .await
        .unwrap();

    assert_eq!(result.text, "Hello from ElevenLabs.");
    assert_eq!(result.language, Some("eng".to_string()));
    assert_eq!(result.segments.len(), 2);
    assert_eq!(result.segments[0].text, "Hello");
    assert_eq!(result.duration_in_seconds, Some(2.5));
}

/// partial: `should include response data with timestamp, modelId and headers`; full port in src/elevenlabs/tests/transcription_model.rs.
#[tokio::test]
async fn should_include_response_data() {
    let server = MockServer::start().await;
    mock_response(
        &server,
        &fixture_response(),
        &[("x-request-id", "test-req")],
    )
    .await;

    let provider = test_provider("test-api-key", server.uri(), None);
    let model = provider.transcription("scribe_v1");

    let result = model
        .do_generate(&options(mock_audio(), "audio/wav"))
        .await
        .unwrap();

    assert!(result.response.timestamp.is_some());
    assert_eq!(result.response.model_id, Some("scribe_v1".to_string()));
}

/// partial: `should use real date when no custom date provider is specified`; full port in src/elevenlabs/tests/transcription_model.rs.
#[tokio::test]
async fn should_use_real_date() {
    let server = MockServer::start().await;
    mock_response(&server, &fixture_response(), &[]).await;

    let provider = test_provider("test-api-key", server.uri(), None);
    let model = provider.transcription("scribe_v1");

    let result = model
        .do_generate(&options(mock_audio(), "audio/wav"))
        .await
        .unwrap();

    assert!(result.response.timestamp.is_some());
    assert_eq!(result.response.model_id, Some("scribe_v1".to_string()));
}

#[tokio::test]
async fn should_handle_no_words() {
    let server = MockServer::start().await;
    mock_response(
        &server,
        &json!({"language_code": "eng", "language_probability": 0.99, "text": "Hello"}),
        &[],
    )
    .await;

    let provider = test_provider("test-api-key", server.uri(), None);
    let model = provider.transcription("scribe_v1");

    let result = model
        .do_generate(&options(mock_audio(), "audio/wav"))
        .await
        .unwrap();

    assert_eq!(result.text, "Hello");
    assert!(result.segments.is_empty());
    assert_eq!(result.duration_in_seconds, None);
}

/// The multipart body a batch transcription sends with `elevenlabs` options.
async fn form_with(elevenlabs: Value) -> (HashMap<String, String>, String) {
    let server = MockServer::start().await;
    mock_response(&server, &fixture_response(), &[]).await;
    let provider = test_provider("test-api-key", server.uri(), None);
    let mut call = options(mock_audio(), "audio/wav");
    call.provider_options =
        Some(serde_json::from_value(json!({ "elevenlabs": elevenlabs })).unwrap());
    provider
        .transcription("scribe_v1")
        .do_generate(&call)
        .await
        .unwrap();
    let requests = server.received_requests().await.unwrap();
    let raw = String::from_utf8_lossy(&requests[0].body).into_owned();
    (parse_multipart(&requests[0].body), raw)
}

/// `providerOptions.elevenlabs` is parsed against
/// `elevenLabsTranscriptionModelOptionsSchema`
/// (elevenlabs-transcription-model.ts getArgs): with the namespace present,
/// a key left out takes the schema's default and is sent (`diarize=true`
/// after the base `diarize=true`, `tag_audio_events=true`,
/// `timestamps_granularity=word`, `file_format=other`); `null` stays out.
#[tokio::test]
async fn should_send_the_schema_defaults_when_the_namespace_is_present() {
    let (form, raw) = form_with(json!({ "languageCode": "en" })).await;
    assert_eq!(form["language_code"], "en");
    assert_eq!(form["tag_audio_events"], "true");
    assert_eq!(form["timestamps_granularity"], "word");
    assert_eq!(form["file_format"], "other");
    assert_eq!(form["diarize"], "true");
    assert_eq!(raw.matches("name=\"diarize\"").count(), 2);

    let (form, raw) = form_with(json!({
        "diarize": null,
        "tagAudioEvents": null,
        "timestampsGranularity": null,
        "fileFormat": null,
    }))
    .await;
    assert_eq!(form["diarize"], "true");
    assert_eq!(raw.matches("name=\"diarize\"").count(), 1);
    assert!(!form.contains_key("tag_audio_events"));
    assert!(!form.contains_key("timestamps_granularity"));
    assert!(!form.contains_key("file_format"));
}

/// A value outside the schema fails with the upstream message before
/// anything is sent.
#[tokio::test]
async fn should_reject_transcription_options_outside_the_schema() {
    let provider = test_provider("test-api-key", "http://127.0.0.1:9", None);
    let model = provider.transcription("scribe_v1");
    for elevenlabs in [
        json!({ "numSpeakers": 33 }),
        json!({ "numSpeakers": 1.5 }),
        json!({ "timestampsGranularity": "sentence" }),
        json!({ "fileFormat": "wav" }),
        json!({ "tagAudioEvents": "no" }),
        json!({ "streaming": { "vadThreshold": 1 } }),
        json!({ "streaming": { "commitStrategy": "auto" } }),
    ] {
        let mut call = options(mock_audio(), "audio/wav");
        call.provider_options =
            Some(serde_json::from_value(json!({ "elevenlabs": elevenlabs })).unwrap());
        let error = model.do_generate(&call).await.unwrap_err();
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

/// `streaming` options on a batch transcription are reported, not sent
/// (elevenlabs-transcription-model.ts getArgs).
/// partial: `warns when streaming options are passed to batch transcription`; full port in src/elevenlabs/tests/transcription_model.rs.
#[tokio::test]
async fn should_warn_about_streaming_options_on_a_batch_transcription() {
    let server = MockServer::start().await;
    mock_response(&server, &fixture_response(), &[]).await;
    let provider = test_provider("test-api-key", server.uri(), None);
    let mut call = options(mock_audio(), "audio/wav");
    call.provider_options = Some(
        serde_json::from_value(
            json!({ "elevenlabs": { "streaming": { "includeTimestamps": true } } }),
        )
        .unwrap(),
    );
    let result = provider
        .transcription("scribe_v1")
        .do_generate(&call)
        .await
        .unwrap();

    assert_eq!(
        result.warnings,
        vec![aimux_provider::shared::Warning::Unsupported {
            feature: "providerOptions.elevenlabs.streaming".to_string(),
            details: Some(
                "ElevenLabs batch transcription does not support streaming options.".to_string()
            ),
        }]
    );
}
