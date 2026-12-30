//! Port of `@ai-sdk/deepgram@3.1.24` `src/deepgram-transcription-model.test.ts`.
//!
//! Harness: upstream sends `transcript-test.mp3` to a test server at
//! `https://api.deepgram.com/v1/listen`; here a [`MockFetch`] answers with the
//! same fixture, and a few stand-in bytes are the audio (no case reads it
//! back). The `customModel` cases build the model from a config with a fixed
//! endpoint, as upstream builds `new DeepgramTranscriptionModel(...)`.
//! Upstream injects the date (`_internal.currentDate`); aimux reads the
//! clock, so timestamps are checked to fall within the call.

use std::sync::Arc;

use serde_json::{Value, json};

use aimux_provider::error::AiMuxError;
use aimux_provider::transcription_model::{
    AudioInput, TranscriptionCallOptions, TranscriptionModel, TranscriptionResult,
};
use aimux_provider_utils::{HeaderMapOpt, Resolvable};

use crate::deepgram::{DeepgramProviderSettings, DeepgramTranscriptionModel, create_deepgram};
use aimux_provider_utils::provider_support::shared::{Endpoint, EndpointConfig, ResolveEndpoint};
use aimux_provider_utils::test_support::mock_fetch::{Canned, MockFetch, Seen};

const LISTEN_URL: &str = "https://api.deepgram.com/v1/listen";

/// `prepareJsonFixtureResponse('deepgram-transcription', headers)`.
fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/deepgram-transcription.json")).unwrap()
}

fn json_response(body: &Value, headers: &[(&str, &str)]) -> Canned {
    let mut all = vec![("content-type".to_string(), "application/json".to_string())];
    all.extend(
        headers
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string())),
    );
    Canned {
        status: 200,
        headers: all,
        body: serde_json::to_vec(body).unwrap(),
    }
}

fn fixture_fetch() -> Arc<MockFetch> {
    MockFetch::new(vec![json_response(&fixture(), &[])])
}

/// `createDeepgram({ apiKey: 'test-api-key', headers })`.
fn provider_model(
    fetch: &Arc<MockFetch>,
    headers: Option<HeaderMapOpt>,
) -> DeepgramTranscriptionModel {
    create_deepgram(DeepgramProviderSettings {
        api_key: Some(Resolvable::Value("test-api-key".to_string())),
        headers,
        fetch: Some(fetch.transport()),
        ..Default::default()
    })
    .unwrap()
    .transcription("nova-3")
}

/// `provider.transcription('nova-3')`.
fn model(fetch: &Arc<MockFetch>) -> DeepgramTranscriptionModel {
    provider_model(fetch, None)
}

/// The base URL and `headers: () => ({})` of upstream's `customModel`.
struct StaticEndpoint;

#[async_trait::async_trait]
impl ResolveEndpoint for StaticEndpoint {
    async fn resolve(&self) -> Result<Endpoint, AiMuxError> {
        Ok(Endpoint {
            base_url: "https://api.deepgram.com".to_string(),
            headers: HeaderMapOpt::new(),
        })
    }
}

/// `new DeepgramTranscriptionModel('nova-3', { provider: 'test-provider',
/// url: () => 'https://api.deepgram.com/v1/listen', headers: () => ({}) })`.
fn custom_model(fetch: &Arc<MockFetch>) -> DeepgramTranscriptionModel {
    DeepgramTranscriptionModel::from_config(
        "nova-3".to_string(),
        EndpointConfig::new(
            "test-provider".to_string(),
            StaticEndpoint,
            Some(fetch.transport()),
        ),
    )
}

/// `{ audio: audioData, mediaType: 'audio/wav', providerOptions }`.
fn call(provider_options: Option<Value>) -> TranscriptionCallOptions {
    let mut call =
        TranscriptionCallOptions::new(AudioInput::Binary(b"audio".to_vec()), "audio/wav");
    call.provider_options = provider_options.map(|value| serde_json::from_value(value).unwrap());
    call
}

async fn generate(
    model: &DeepgramTranscriptionModel,
    call: &TranscriptionCallOptions,
) -> TranscriptionResult {
    model.do_generate(call).await.unwrap()
}

/// `new URL(server.calls[0].requestUrl).searchParams.get(key)`.
fn query_param(seen: &Seen, key: &str) -> Option<String> {
    url::Url::parse(&seen.url)
        .unwrap()
        .query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
}

/// `searchParams.getAll(key)`.
fn query_values(seen: &Seen, key: &str) -> Vec<String> {
    url::Url::parse(&seen.url)
        .unwrap()
        .query_pairs()
        .filter(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
        .collect()
}

/// `providerMetadata.deepgram` of a result, as JSON.
fn deepgram_metadata(result: &TranscriptionResult) -> Option<Value> {
    result
        .provider_metadata
        .as_ref()
        .map(|metadata| serde_json::to_value(metadata).unwrap()["deepgram"].clone())
}

/// A body with one channel: `detected_language` when given.
fn inline_response(transcript: &str, detected_language: Option<&str>) -> Value {
    let mut channel = json!({ "alternatives": [{ "transcript": transcript, "words": [] }] });
    if let Some(language) = detected_language {
        channel["detected_language"] = json!(language);
    }
    json!({ "metadata": { "duration": 1.0 }, "results": { "channels": [channel] } })
}

mod do_generate {
    use super::*;

    mod transcription {
        use super::*;

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › transcription › should pass the model
        ///
        /// Upstream checks only that the multipart body matches `{}`; the
        /// model is a query parameter.
        #[tokio::test]
        async fn should_pass_the_model() {
            let fetch = fixture_fetch();
            generate(&model(&fetch), &call(None)).await;

            let seen = &fetch.seen()[0];
            assert!(seen.url.starts_with(LISTEN_URL), "{}", seen.url);
            assert_eq!(query_param(seen, "model").as_deref(), Some("nova-3"));
        }

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › transcription › should pass headers
        ///
        /// The user-agent part (`ai-sdk-deepgram/<version>`) is not sent on
        /// this branch; #444 adds it with its own test. Only the headers are
        /// compared here.
        #[tokio::test]
        async fn should_pass_headers() {
            let fetch = fixture_fetch();
            let model = provider_model(
                &fetch,
                Some(
                    [(
                        "Custom-Provider-Header".to_string(),
                        Some("provider-header-value".to_string()),
                    )]
                    .into(),
                ),
            );
            let mut call = call(None);
            call.headers = Some(
                [(
                    "Custom-Request-Header".to_string(),
                    "request-header-value".to_string(),
                )]
                .into(),
            );
            generate(&model, &call).await;

            let headers = &fetch.seen()[0].headers;
            assert_eq!(headers["authorization"], "Token test-api-key");
            assert_eq!(headers["content-type"], "audio/wav");
            assert_eq!(headers["custom-provider-header"], "provider-header-value");
            assert_eq!(headers["custom-request-header"], "request-header-value");
        }

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › transcription › should extract the transcription text
        #[tokio::test]
        async fn should_extract_the_transcription_text() {
            let fetch = fixture_fetch();
            let result = generate(&model(&fetch), &call(None)).await;

            assert_eq!(
                result.text,
                "galileo was an american robotic space program that studied the planet jupiter and its moons as well as several other solar system bodies named after the italian astronomer galileo galilei the galileo spacecraft consisted of an orbiter and an atmospheric entry probe it was delivered into earth orbit on october eighteen nineteen eighty nine by space shuttle atlantis on the sts-thirty four mission and arrived at jupiter on december seven nineteen ninety five after gravity assist flybys of venus and earth and became the first spacecraft to orbit jupiter"
            );
        }

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › transcription › should pass detectLanguage as detect_language query parameter
        #[tokio::test]
        async fn should_pass_detect_language_as_detect_language_query_parameter() {
            let fetch = fixture_fetch();
            generate(
                &model(&fetch),
                &call(Some(json!({ "deepgram": { "detectLanguage": true } }))),
            )
            .await;

            assert!(fetch.seen()[0].url.contains("detect_language=true"));
        }

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › transcription › should return detected language from response
        #[tokio::test]
        async fn should_return_detected_language_from_response() {
            let fetch = fixture_fetch();
            let result = generate(
                &model(&fetch),
                &call(Some(json!({ "deepgram": { "detectLanguage": true } }))),
            )
            .await;

            assert_eq!(result.language.as_deref(), Some("en"));
        }

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › transcription › should not send diarize by default
        #[tokio::test]
        async fn should_not_send_diarize_by_default() {
            let fetch = fixture_fetch();
            generate(&model(&fetch), &call(None)).await;

            assert!(!fetch.seen()[0].url.contains("diarize"));
        }

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › transcription › should pass diarize when explicitly enabled
        #[tokio::test]
        async fn should_pass_diarize_when_explicitly_enabled() {
            let fetch = fixture_fetch();
            generate(
                &model(&fetch),
                &call(Some(json!({ "deepgram": { "diarize": true } }))),
            )
            .await;

            assert!(fetch.seen()[0].url.contains("diarize=true"));
        }

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › transcription › should pass keyterm, paragraphs, intents, sentiment, and replace as query parameters
        #[tokio::test]
        async fn should_pass_keyterm_paragraphs_intents_sentiment_and_replace_as_query_parameters()
        {
            let fetch = fixture_fetch();
            generate(
                &model(&fetch),
                &call(Some(json!({ "deepgram": {
                    "keyterm": "galileo",
                    "paragraphs": true,
                    "intents": true,
                    "sentiment": true,
                    "redact": "numbers",
                    "replace": "[redacted]",
                } }))),
            )
            .await;

            let seen = &fetch.seen()[0];
            assert_eq!(query_param(seen, "keyterm").as_deref(), Some("galileo"));
            assert_eq!(query_param(seen, "paragraphs").as_deref(), Some("true"));
            assert_eq!(query_param(seen, "intents").as_deref(), Some("true"));
            assert_eq!(query_param(seen, "sentiment").as_deref(), Some("true"));
            assert_eq!(query_param(seen, "redact").as_deref(), Some("numbers"));
            assert_eq!(query_param(seen, "replace").as_deref(), Some("[redacted]"));
        }

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › transcription › should send each redact entry as its own query parameter
        #[tokio::test]
        async fn should_send_each_redact_entry_as_its_own_query_parameter() {
            let fetch = fixture_fetch();
            generate(
                &model(&fetch),
                &call(Some(json!({ "deepgram": { "redact": ["pci", "pii"] } }))),
            )
            .await;

            let seen = &fetch.seen()[0];
            assert_eq!(query_values(seen, "redact"), vec!["pci", "pii"]);
            assert!(
                seen.url.contains("redact=pci&redact=pii"),
                "expected repeated redact parameters, got {}",
                seen.url
            );
        }

        #[tokio::test]
        async fn should_preserve_boolean_and_singleton_redact_query_parameter() {
            let fetch_true = fixture_fetch();
            generate(
                &model(&fetch_true),
                &call(Some(json!({ "deepgram": { "redact": true } }))),
            )
            .await;

            let fetch_false = fixture_fetch();
            generate(
                &model(&fetch_false),
                &call(Some(json!({ "deepgram": { "redact": false } }))),
            )
            .await;

            assert_eq!(query_values(&fetch_true.seen()[0], "redact"), vec!["true"]);
            assert_eq!(
                query_values(&fetch_false.seen()[0], "redact"),
                vec!["false"]
            );
        }

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › transcription › should pass redactUsage %s as the redact_usage query parameter
        #[tokio::test]
        async fn should_pass_redact_usage_as_redact_usage_query_parameter() {
            let fetch = fixture_fetch();
            generate(
                &model(&fetch),
                &call(Some(json!({ "deepgram": { "redactUsage": true } }))),
            )
            .await;

            assert_eq!(
                query_param(&fetch.seen()[0], "redact_usage").as_deref(),
                Some("true")
            );
        }

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › transcription › should send each keyterm entry as its own query parameter
        #[tokio::test]
        async fn should_send_keyterm_list_as_repeated_query_parameters_and_skip_blank_entries() {
            let fetch = fixture_fetch();
            generate(
                &model(&fetch),
                &call(Some(json!({ "deepgram": { "keyterm": [
                    "galileo",
                    "   ",
                    "",
                    "space probe",
                    "\u{FEFF}",
                ] } }))),
            )
            .await;

            assert_eq!(
                query_values(&fetch.seen()[0], "keyterm"),
                vec!["galileo", "space probe"]
            );
        }

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › transcription › should skip empty and whitespace-only keyterm entries in %j
        #[tokio::test]
        async fn should_send_no_keyterm_when_every_list_entry_is_blank() {
            let fetch = fixture_fetch();
            generate(
                &model(&fetch),
                &call(Some(json!({ "deepgram": { "keyterm": ["", " \t "] } }))),
            )
            .await;

            assert_eq!(
                query_values(&fetch.seen()[0], "keyterm"),
                Vec::<String>::new()
            );
            assert!(!fetch.seen()[0].url.contains("keyterm"));
        }
    }

    mod provider_metadata {
        use super::*;

        // Upstream (@ai-sdk/deepgram): src/deepgram-transcription-model.test.ts › doGenerate › provider metadata (local boundary variant: entities, speakers, and usage).
        #[tokio::test]
        async fn should_extract_audio_intelligence_entities_speakers_and_usage() {
            let fetch = MockFetch::new(vec![json_response(
                &json!({
                    "metadata": {
                        "duration": 1.0,
                        "summary_info": {
                            "model_uuid": "summary-uuid",
                            "input_tokens": 10,
                            "output_tokens": 3,
                            "ignored": true
                        },
                        "topics_info": {
                            "model_uuid": "topics-uuid",
                            "input_tokens": 0,
                            "output_tokens": -1
                        },
                        "intents_info": {
                            "input_tokens": 2.0,
                            "output_tokens": "bad"
                        },
                        "sentiment_info": {}
                    },
                    "results": {
                        "summary": { "short": "A summary", "result": "success" },
                        "topics": { "segments": [
                            {
                                "text": "space",
                                "start_word": 0,
                                "end_word": 2,
                                "topics": [
                                    { "topic": "astronomy", "confidence_score": 0.9 },
                                    { "topic": 1 }
                                ]
                            },
                            {
                                "text": "dropped",
                                "start_word": 0,
                                "end_word": 1,
                                "topics": [{ "topic": 1 }]
                            },
                            "not-a-record",
                            {
                                "text": "empty",
                                "start_word": 3,
                                "end_word": 4,
                                "topics": []
                            }
                        ] },
                        "intents": { "segments": [{
                            "text": "intent",
                            "start_word": 0,
                            "end_word": 1,
                            "intents": [{ "intent": "inform", "confidence_score": 0.8 }]
                        }] },
                        "sentiments": {
                            "segments": [{
                                "text": "good",
                                "start_word": 0,
                                "end_word": 1,
                                "sentiment": "positive",
                                "sentiment_score": 0.7
                            }],
                            "average": {
                                "sentiment": "positive",
                                "sentiment_score": 0.6
                            }
                        },
                        "channels": [
                            {
                                "alternatives": [{
                                    "transcript": "hello world",
                                    "words": [
                                        {
                                            "word": "hello",
                                            "punctuated_word": "Hello",
                                            "start": 0.0,
                                            "end": 0.5,
                                            "speaker": 0,
                                            "speaker_confidence": 0.9
                                        },
                                        { "word": "world", "start": 0.5, "end": 0.9 }
                                    ],
                                    "entities": [
                                        {
                                            "label": "PERSON",
                                            "value": "Galileo",
                                            "raw_value": "galileo",
                                            "confidence": 0.95,
                                            "start_word": 0,
                                            "end_word": 1
                                        },
                                        {
                                            "label": "ORG",
                                            "value": "NASA",
                                            "raw_value": 123,
                                            "start_word": 1,
                                            "end_word": 2
                                        },
                                        { "label": "BROKEN" }
                                    ]
                                }]
                            },
                            {
                                "alternatives": [{
                                    "transcript": "other",
                                    "words": [],
                                    "entities": []
                                }]
                            }
                        ],
                        "utterances": [
                            {
                                "transcript": "hello world",
                                "start": 0.0,
                                "end": 1.0,
                                "channel": 1,
                                "speaker": 0,
                                "confidence": 0.9
                            },
                            { "transcript": "no channel", "start": 1.0, "end": 2.0 }
                        ]
                    }
                }),
                &[],
            )]);
            let result = generate(&model(&fetch), &call(None)).await;

            assert_eq!(
                deepgram_metadata(&result),
                Some(json!({
                    "summary": { "short": "A summary", "result": "success" },
                    "topics": { "segments": [
                        {
                            "text": "space",
                            "startWord": 0,
                            "endWord": 2,
                            "topics": [{ "topic": "astronomy", "confidenceScore": 0.9 }]
                        },
                        {
                            "text": "empty",
                            "startWord": 3,
                            "endWord": 4,
                            "topics": []
                        }
                    ] },
                    "intents": { "segments": [{
                        "text": "intent",
                        "startWord": 0,
                        "endWord": 1,
                        "intents": [{ "intent": "inform", "confidenceScore": 0.8 }]
                    }] },
                    "sentiments": {
                        "segments": [{
                            "text": "good",
                            "startWord": 0,
                            "endWord": 1,
                            "sentiment": "positive",
                            "sentimentScore": 0.7
                        }],
                        "average": {
                            "sentiment": "positive",
                            "sentimentScore": 0.6
                        }
                    },
                    "entities": [
                        {
                            "channelIndex": 0,
                            "label": "PERSON",
                            "value": "Galileo",
                            "rawValue": "galileo",
                            "confidence": 0.95,
                            "startWord": 0,
                            "endWord": 1
                        },
                        {
                            "channelIndex": 0,
                            "label": "ORG",
                            "value": "NASA",
                            "startWord": 1,
                            "endWord": 2
                        }
                    ],
                    "speakerLabels": [{
                        "channelIndex": 0,
                        "text": "hello",
                        "startSecond": 0,
                        "endSecond": 0.5,
                        "speaker": 0,
                        "speakerConfidence": 0.9
                    }],
                    "utterances": [
                        {
                            "channelIndex": 1,
                            "text": "hello world",
                            "startSecond": 0,
                            "endSecond": 1,
                            "speaker": 0,
                            "confidence": 0.9
                        },
                        {
                            "channelIndex": 0,
                            "text": "no channel",
                            "startSecond": 1,
                            "endSecond": 2
                        }
                    ],
                    "usage": {
                        "summary": {
                            "modelUuid": "summary-uuid",
                            "inputTokens": 10,
                            "outputTokens": 3
                        },
                        "topics": {
                            "modelUuid": "topics-uuid",
                            "inputTokens": 0
                        },
                        "intents": { "inputTokens": 2 }
                    }
                }))
            );
        }

        // Upstream (@ai-sdk/deepgram): src/deepgram-transcription-model.test.ts › doGenerate › provider metadata (local boundary variant: malformed metadata is dropped).
        #[tokio::test]
        async fn should_leave_out_malformed_metadata_without_failing_the_call() {
            let fetch = MockFetch::new(vec![json_response(
                &json!({
                    "metadata": {
                        "duration": 1.0,
                        "summary_info": "not-an-object",
                        "topics_info": { "input_tokens": -1 }
                    },
                    "results": {
                        "summary": { "short": 123, "result": "success" },
                        "topics": "not-an-object",
                        "intents": { "segments": [{ "text": 1 }] },
                        "sentiments": { "average": { "sentiment": 1 } },
                        "channels": [],
                        "utterances": [{ "transcript": 1 }]
                    }
                }),
                &[],
            )]);
            let result = generate(&model(&fetch), &call(None)).await;

            assert_eq!(result.text, "");
            assert_eq!(deepgram_metadata(&result), None);
        }

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › provider metadata › should keep an entity whose raw_value is %s, with rawValue only for a string
        #[tokio::test]
        async fn should_keep_an_entity_when_raw_value_is_not_a_string() {
            let fetch = MockFetch::new(vec![json_response(
                &json!({
                    "metadata": { "duration": 1.0 },
                    "results": { "channels": [{
                        "alternatives": [{
                            "transcript": "hello",
                            "words": [],
                            "entities": [{
                                "label": "PERSON",
                                "value": "Galileo",
                                "raw_value": { "bad": true },
                                "start_word": 0,
                                "end_word": 1
                            }]
                        }]
                    }] }
                }),
                &[],
            )]);
            let result = generate(&model(&fetch), &call(None)).await;

            assert_eq!(
                deepgram_metadata(&result),
                Some(json!({
                    "entities": [{
                        "channelIndex": 0,
                        "label": "PERSON",
                        "value": "Galileo",
                        "startWord": 0,
                        "endWord": 1
                    }]
                }))
            );
        }

        // Upstream (@ai-sdk/deepgram): src/deepgram-transcription-model.test.ts › doGenerate › provider metadata (local boundary variant: warnings and control-character sanitization).
        #[tokio::test]
        async fn should_extract_response_warnings_and_sanitize_text() {
            let fetch = MockFetch::new(vec![json_response(
                &json!({
                    "metadata": {
                        "duration": 1.0,
                        "warnings": [
                            {
                                "type": "unsupported_language",
                                "parameter": "language",
                                "message": "line1\nline2"
                            },
                            {
                                "type": "other",
                                "parameter": " keyterm ",
                                "message": "bad\tvalue"
                            },
                            { "type": "other", "message": 123 },
                            { "type": "unsupported_feature", "parameter": "  " }
                        ]
                    },
                    "results": { "channels": [] }
                }),
                &[],
            )]);
            let result = generate(&model(&fetch), &call(None)).await;

            assert_eq!(
                result.warnings,
                vec![
                    aimux_provider::shared::Warning::Unsupported {
                        feature: "providerOptions.deepgram.language".to_string(),
                        details: Some("line1\\nline2".to_string()),
                    },
                    aimux_provider::shared::Warning::Other {
                        message: "Deepgram keyterm: bad\\tvalue".to_string(),
                    },
                ]
            );
        }
    }

    mod response_headers {
        use super::*;

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › response headers › should include response data with timestamp, modelId and headers
        ///
        /// Upstream's snapshot is `{ body, headers, modelId, timestamp }`:
        /// the body is the fixture, the headers include the test's two.
        #[tokio::test]
        async fn should_include_response_data_with_timestamp_model_id_and_headers() {
            let fetch = MockFetch::new(vec![json_response(
                &fixture(),
                &[
                    ("x-request-id", "test-request-id"),
                    ("x-ratelimit-remaining", "123"),
                ],
            )]);
            let before = aimux_provider::Timestamp::now();
            let result = generate(&custom_model(&fetch), &call(None)).await;
            let after = aimux_provider::Timestamp::now();

            let response = result.response;
            assert_eq!(response.body, Some(fixture()));
            let headers = response.headers.expect("response headers");
            assert_eq!(headers["x-request-id"], "test-request-id");
            assert_eq!(headers["x-ratelimit-remaining"], "123");
            assert_eq!(response.model_id.as_deref(), Some("nova-3"));
            let timestamp = response.timestamp.expect("a timestamp");
            assert!(before <= timestamp && timestamp <= after);
        }
    }

    mod response_metadata {
        use super::*;

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › response metadata › should use real date when no custom date provider is specified
        #[tokio::test]
        async fn should_use_real_date_when_no_custom_date_provider_is_specified() {
            let fetch = fixture_fetch();
            let before = aimux_provider::Timestamp::now();
            let result = generate(&custom_model(&fetch), &call(None)).await;
            let after = aimux_provider::Timestamp::now();

            let timestamp = result.response.timestamp.expect("a timestamp");
            assert!(before <= timestamp && timestamp <= after);
            assert_eq!(result.response.model_id.as_deref(), Some("nova-3"));
        }
    }

    mod language_detection {
        use super::*;

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › language detection › should return detected language from inline response
        #[tokio::test]
        async fn should_return_detected_language_from_inline_response() {
            let fetch = MockFetch::new(vec![json_response(
                &inline_response("hej", Some("sv")),
                &[],
            )]);
            let result = generate(
                &model(&fetch),
                &call(Some(json!({ "deepgram": { "detectLanguage": true } }))),
            )
            .await;

            assert_eq!(result.language.as_deref(), Some("sv"));
        }

        /// upstream: @ai-sdk/deepgram src/deepgram-transcription-model.test.ts › doGenerate › language detection › should return undefined language when not detected
        #[tokio::test]
        async fn should_return_undefined_language_when_not_detected() {
            let fetch = MockFetch::new(vec![json_response(&inline_response("hello", None), &[])]);
            let result = generate(&model(&fetch), &call(None)).await;

            assert_eq!(result.language, None);
        }
    }
}
