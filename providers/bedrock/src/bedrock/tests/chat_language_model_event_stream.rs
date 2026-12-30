use futures::StreamExt;
use serde_json::{Value, json};

use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::options::CallOptions;
use aimux_provider::stream_part::StreamPart;
use aimux_provider_utils::Resolvable;

use crate::bedrock::{AmazonBedrockProviderSettings, BedrockModel, create_amazon_bedrock};
use aimux_provider_utils::test_support::mock_fetch::{Canned, MockFetch};

/// `TEST_PROMPT`: one user text part.
fn test_options() -> CallOptions {
    serde_json::from_value(json!({
        "prompt": [{ "role": "user", "content": [{ "type": "text", "text": "Hello" }] }],
        "includeRawChunks": false,
    }))
    .expect("valid call options")
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 0 {
                crc >> 1
            } else {
                (crc >> 1) ^ 0xEDB8_8320
            };
        }
    }
    !crc
}

/// `codec.encode({ headers, body })` of `@smithy/eventstream-codec`, with
/// string headers.
fn encode(headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut header_bytes = Vec::new();
    for (name, value) in headers {
        header_bytes.push(u8::try_from(name.len()).expect("short header name"));
        header_bytes.extend_from_slice(name.as_bytes());
        header_bytes.push(7);
        header_bytes.extend_from_slice(
            &u16::try_from(value.len())
                .expect("short value")
                .to_be_bytes(),
        );
        header_bytes.extend_from_slice(value.as_bytes());
    }
    let total = u32::try_from(16 + header_bytes.len() + body.len()).expect("small frame");
    let headers_length = u32::try_from(header_bytes.len()).expect("small headers");
    let mut frame = Vec::new();
    frame.extend_from_slice(&total.to_be_bytes());
    frame.extend_from_slice(&headers_length.to_be_bytes());
    let prelude_crc = crc32(&frame);
    frame.extend_from_slice(&prelude_crc.to_be_bytes());
    frame.extend_from_slice(&header_bytes);
    frame.extend_from_slice(body);
    let message_crc = crc32(&frame);
    frame.extend_from_slice(&message_crc.to_be_bytes());
    frame
}

/// `createEvent(eventType, data)`.
fn create_event(event_type: &str, data: &str) -> Vec<u8> {
    encode(
        &[(":message-type", "event"), (":event-type", event_type)],
        data.as_bytes(),
    )
}

/// A model whose every request is answered with `frames` as an
/// `application/vnd.amazon.eventstream` body.
fn model_streaming(model_id: &str, frames: &[Vec<u8>]) -> BedrockModel {
    let mock = MockFetch::new(vec![Canned {
        status: 200,
        headers: vec![(
            "content-type".into(),
            "application/vnd.amazon.eventstream".into(),
        )],
        body: frames.concat(),
    }]);
    create_amazon_bedrock(AmazonBedrockProviderSettings {
        api_key: Some(Resolvable::Value("test-api-key".into())),
        region: Some("us-east-1".into()),
        base_url: Some("https://bedrock-runtime.us-east-1.amazonaws.com".into()),
        fetch: Some(mock.transport()),
        ..Default::default()
    })
    .expect("valid settings")
    .chat(model_id)
}

/// `convertReadableStreamToArray(stream)`, keeping what the stream threw.
async fn stream_items(model: &BedrockModel) -> Vec<Result<StreamPart, AiMuxError>> {
    model
        .do_stream(&test_options())
        .await
        .expect("stream starts")
        .stream
        .collect()
        .await
}

/// The parts of a stream that must not throw, as AI SDK JSON.
async fn stream_parts(model: &BedrockModel) -> Vec<Value> {
    stream_items(model)
        .await
        .into_iter()
        .map(|item| serde_json::to_value(item.expect("stream does not throw")).unwrap())
        .collect()
}

/// `rejects.toThrow(message)`: the stream throws an error whose message
/// contains `message`.
fn assert_throws(items: &[Result<StreamPart, AiMuxError>], message: &str) {
    let error = items
        .iter()
        .find_map(|item| item.as_ref().err())
        .unwrap_or_else(|| panic!("stream did not throw; expected {message:?}"));
    assert!(
        error.to_string().contains(message),
        "expected the error to contain {message:?}, got {error}"
    );
}

/// `expect.objectContaining(expected)`: every expected key is present and
/// equal.
fn object_containing(actual: &Value, expected: &Value) -> bool {
    expected
        .as_object()
        .expect("expected object")
        .iter()
        .all(|(key, value)| actual.get(key) == Some(value))
}

/// `expect(parts).toEqual(expect.arrayContaining(expected))` of
/// `objectContaining` elements.
fn assert_contains_all(parts: &[Value], expected: &[Value]) {
    for wanted in expected {
        assert!(
            parts.iter().any(|part| object_containing(part, wanted)),
            "no part matches {wanted} in {parts:?}"
        );
    }
}

/// `expect(actual).toMatchObject(expected)`.
fn assert_match_object(actual: &Value, expected: &Value) {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => {
            for (key, value) in expected {
                let found = actual
                    .get(key)
                    .unwrap_or_else(|| panic!("missing {key}; expected {value}"));
                assert_match_object(found, value);
            }
        }
        (Value::Array(actual), Value::Array(expected)) => {
            assert_eq!(actual.len(), expected.len());
            for (found, value) in actual.iter().zip(expected) {
                assert_match_object(found, value);
            }
        }
        _ => assert_eq!(actual, expected),
    }
}

mod amazon_bedrock_chat_language_model_do_stream {
    use super::*;

    /// upstream: @ai-sdk/amazon-bedrock src/amazon-bedrock-chat-language-model-event-stream.test.ts › AmazonBedrockChatLanguageModel doStream › surfaces event stream decoding failures
    #[tokio::test]
    async fn surfaces_event_stream_decoding_failures() {
        let mut corrupted_frame = create_event("contentBlockDelta", "corrupted");
        let last = corrupted_frame.len() - 1;
        corrupted_frame[last] ^= 0xff;
        let model = model_streaming(
            "anthropic.claude-3-haiku-20240307-v1:0",
            &[
                corrupted_frame,
                create_event(
                    "contentBlockDelta",
                    &json!({ "contentBlockIndex": 0, "delta": { "text": "later" } }).to_string(),
                ),
            ],
        );

        assert_throws(&stream_items(&model).await, "The message checksum");
    }

    /// upstream: @ai-sdk/amazon-bedrock src/amazon-bedrock-chat-language-model-event-stream.test.ts › AmazonBedrockChatLanguageModel doStream › rejects a truncated event stream frame at EOF
    #[tokio::test]
    async fn rejects_a_truncated_event_stream_frame_at_eof() {
        let text_frame = create_event(
            "contentBlockDelta",
            &json!({ "contentBlockIndex": 0, "delta": { "text": "partial result" } }).to_string(),
        );
        let message_stop_frame = create_event(
            "messageStop",
            &json!({ "stopReason": "end_turn" }).to_string(),
        );
        let truncated = message_stop_frame[..message_stop_frame.len() - 1].to_vec();
        let model = model_streaming(
            "anthropic.claude-3-haiku-20240307-v1:0",
            &[text_frame, truncated],
        );

        assert_throws(
            &stream_items(&model).await,
            "Incomplete Amazon Bedrock event-stream frame",
        );
    }

    /// upstream: @ai-sdk/amazon-bedrock src/amazon-bedrock-chat-language-model-event-stream.test.ts › AmazonBedrockChatLanguageModel doStream › reports interruption at a complete frame boundary without messageStop
    #[tokio::test]
    async fn allows_eof_at_a_complete_frame_boundary_without_message_stop() {
        let model = model_streaming(
            "anthropic.claude-3-haiku-20240307-v1:0",
            &[create_event(
                "contentBlockDelta",
                &json!({ "contentBlockIndex": 0, "delta": { "text": "complete frame" } })
                    .to_string(),
            )],
        );

        assert_contains_all(
            &stream_parts(&model).await,
            &[
                json!({ "type": "text-delta", "delta": "complete frame" }),
                json!({ "type": "finish", "finishReason": { "unified": "interrupted" } }),
            ],
        );
    }

    /// upstream: @ai-sdk/amazon-bedrock src/amazon-bedrock-chat-language-model-event-stream.test.ts › AmazonBedrockChatLanguageModel doStream › surfaces $exceptionType frames as stream errors
    #[tokio::test]
    async fn surfaces_exception_type_frames_as_stream_errors() {
        for (exception_type, status_code, is_retryable) in [
            ("internalServerException", 500, true),
            ("modelStreamErrorException", 424, true),
            ("serviceUnavailableException", 503, true),
            ("throttlingException", 429, true),
            ("validationException", 400, false),
        ] {
            let exception = json!({ "message": format!("Modeled exception: {exception_type}") });
            let exception_frame = encode(
                &[
                    (":message-type", "exception"),
                    (":exception-type", exception_type),
                    (":content-type", "application/json"),
                ],
                exception.to_string().as_bytes(),
            );
            let model =
                model_streaming("anthropic.claude-3-haiku-20240307-v1:0", &[exception_frame]);

            let parts: Vec<StreamPart> = stream_items(&model)
                .await
                .into_iter()
                .map(|item| item.expect("stream does not throw"))
                .collect();
            let error_part = &parts[parts.len() - 2];

            let StreamPart::Error { error } = error_part else {
                panic!("Expected an error part, got {error_part:?}");
            };
            // `isProviderStreamError`: the provider's typed stream error.
            let AiMuxError::ApiCall(error) = error else {
                panic!("expected a provider stream error, got {error:?}");
            };
            assert_match_object(
                &json!({
                    "message": error.message,
                    "type": error.provider_code,
                    "statusCode": error.status_code,
                    "isRetryable": error.is_retryable,
                    "data": error.data,
                }),
                &json!({
                    "message": exception["message"],
                    "type": exception_type,
                    "statusCode": status_code,
                    "isRetryable": is_retryable,
                    "data": { exception_type: exception },
                }),
            );
            assert_match_object(
                &serde_json::to_value(&parts[parts.len() - 1]).unwrap(),
                &json!({ "type": "finish", "finishReason": { "unified": "error" } }),
            );
        }
    }

    // Not an upstream case: an exception frame's error carries the request
    // body bounded and redacted, and the frame as its response body, like
    // every other provider's in-stream error.
    #[tokio::test]
    async fn exception_frame_error_redacts_the_request_body() {
        let long_prompt = "a".repeat(5000);
        let exception = json!({ "message": "Too many requests" });
        let model = model_streaming(
            "anthropic.claude-3-haiku-20240307-v1:0",
            &[encode(
                &[
                    (":message-type", "exception"),
                    (":exception-type", "throttlingException"),
                    (":content-type", "application/json"),
                ],
                exception.to_string().as_bytes(),
            )],
        );
        let options: CallOptions = serde_json::from_value(json!({
            "prompt": [{ "role": "user", "content": [{ "type": "text", "text": long_prompt }] }],
        }))
        .expect("valid call options");

        let parts: Vec<StreamPart> = model
            .do_stream(&options)
            .await
            .expect("stream starts")
            .stream
            .map(|item| item.expect("stream does not throw"))
            .collect()
            .await;
        let Some(StreamPart::Error {
            error: AiMuxError::ApiCall(error),
        }) = parts
            .iter()
            .find(|part| matches!(part, StreamPart::Error { .. }))
        else {
            panic!("expected a provider stream error, got {parts:?}");
        };

        let request_body = error.request_body_values.to_string();
        assert!(!request_body.contains(&long_prompt));
        assert!(request_body.contains("[STRING 5000 bytes]"));
        assert_eq!(
            error.response_body,
            Some(json!({ "throttlingException": exception }).to_string())
        );
    }

    /// upstream: @ai-sdk/amazon-bedrock src/amazon-bedrock-chat-language-model-event-stream.test.ts › AmazonBedrockChatLanguageModel doStream › streams reasoning redacted as `redactedContent` for replay
    #[tokio::test]
    async fn streams_reasoning_redacted_as_redacted_content_for_replay() {
        let model = model_streaming(
            "us.openai.gpt-5.6-luna",
            &[
                create_event(
                    "contentBlockDelta",
                    &json!({
                        "contentBlockIndex": 0,
                        "delta": { "reasoningContent": { "redactedContent": "encrypted-reasoning-" } },
                    })
                    .to_string(),
                ),
                create_event(
                    "contentBlockDelta",
                    &json!({
                        "contentBlockIndex": 0,
                        "delta": { "reasoningContent": { "redactedContent": "payload" } },
                    })
                    .to_string(),
                ),
                create_event(
                    "contentBlockStop",
                    &json!({ "contentBlockIndex": 0 }).to_string(),
                ),
                create_event(
                    "contentBlockDelta",
                    &json!({ "contentBlockIndex": 1, "delta": { "text": "The answer is 42." } })
                        .to_string(),
                ),
                create_event(
                    "contentBlockStop",
                    &json!({ "contentBlockIndex": 1 }).to_string(),
                ),
                create_event("messageStop", &json!({ "stopReason": "end_turn" }).to_string()),
            ],
        );

        let parts = stream_parts(&model).await;

        let errors: Vec<&Value> = parts
            .iter()
            .filter(|part| part["type"] == json!("error"))
            .collect();
        assert_eq!(errors, Vec::<&Value>::new());
        assert_contains_all(
            &parts,
            &[
                json!({ "type": "reasoning-start", "id": "0" }),
                json!({
                    "type": "reasoning-end",
                    "id": "0",
                    "providerMetadata": {
                        "amazonBedrock": { "redactedContent": "encrypted-reasoning-payload" },
                        "bedrock": { "redactedContent": "encrypted-reasoning-payload" },
                    },
                }),
                json!({ "type": "text-delta", "delta": "The answer is 42." }),
            ],
        );
    }

    /// upstream: @ai-sdk/amazon-bedrock src/amazon-bedrock-chat-language-model-event-stream.test.ts › AmazonBedrockChatLanguageModel doStream › keeps multiple redacted reasoning blocks separate
    #[tokio::test]
    async fn keeps_multiple_redacted_reasoning_blocks_separate() {
        let model = model_streaming(
            "us.openai.gpt-5.6-luna",
            &[
                create_event(
                    "contentBlockDelta",
                    &json!({
                        "contentBlockIndex": 0,
                        "delta": { "reasoningContent": { "redactedContent": "first-payload" } },
                    })
                    .to_string(),
                ),
                create_event(
                    "contentBlockStop",
                    &json!({ "contentBlockIndex": 0 }).to_string(),
                ),
                create_event(
                    "contentBlockDelta",
                    &json!({
                        "contentBlockIndex": 1,
                        "delta": { "reasoningContent": { "redactedContent": "second-payload" } },
                    })
                    .to_string(),
                ),
                create_event(
                    "contentBlockStop",
                    &json!({ "contentBlockIndex": 1 }).to_string(),
                ),
                create_event(
                    "contentBlockDelta",
                    &json!({ "contentBlockIndex": 2, "delta": { "text": "The answer is 42." } })
                        .to_string(),
                ),
                create_event(
                    "contentBlockStop",
                    &json!({ "contentBlockIndex": 2 }).to_string(),
                ),
                create_event(
                    "messageStop",
                    &json!({ "stopReason": "end_turn" }).to_string(),
                ),
            ],
        );

        let parts = stream_parts(&model).await;

        let errors: Vec<&Value> = parts
            .iter()
            .filter(|part| part["type"] == json!("error"))
            .collect();
        assert_eq!(errors, Vec::<&Value>::new());
        let reasoning_ends: Vec<&Value> = parts
            .iter()
            .filter(|part| part["type"] == json!("reasoning-end"))
            .collect();
        assert_eq!(
            reasoning_ends,
            vec![
                &json!({
                    "type": "reasoning-end",
                    "id": "0",
                    "providerMetadata": {
                        "amazonBedrock": { "redactedContent": "first-payload" },
                        "bedrock": { "redactedContent": "first-payload" },
                    },
                }),
                &json!({
                    "type": "reasoning-end",
                    "id": "1",
                    "providerMetadata": {
                        "amazonBedrock": { "redactedContent": "second-payload" },
                        "bedrock": { "redactedContent": "second-payload" },
                    },
                }),
            ]
        );
    }
}

// ── Older ports (previously `tests/bedrock_remaining_test.rs`) ──
//
// Remaining Amazon Bedrock upstream tests, restored from the tool-types branch.
//
// Pinned translation sources (`amazon-bedrock/src/`):
// - `normalize-tool-call-id.test.ts`
// - `convert-amazon-bedrock-usage.test.ts` (raw echo)
// - `amazon-bedrock-provider.test.ts` (factory/auth variants)
// - `convert-to-amazon-bedrock-chat-messages.test.ts` (Mistral IDs)
// - `amazon-bedrock-chat-language-model.test.ts` (request/response cases)

mod bedrock_remaining {
    use crate::bedrock::tests::remaining_support::*;

    use futures::StreamExt;

    use aimux_provider::language_model::LanguageModel;

    use aimux_provider_utils::test_support::mock_fetch::{Canned, MockFetch};

    /// TS: "surfaces event stream decoding failures" — a frame whose message
    /// checksum does not match fails the stream with `@smithy/eventstream-codec`'s
    /// message.
    #[tokio::test]
    async fn stream_message_checksum_mismatch_error() {
        let mut body_bytes = crate::bedrock::event_stream_decoder::encode_message(
            "event",
            "contentBlockDelta",
            r#"{"contentBlockIndex":0,"delta":{"text":"hi"}}"#,
        );
        let last = body_bytes.len() - 4;
        let computed = u32::from_be_bytes(body_bytes[last..].try_into().unwrap());
        body_bytes[last..].copy_from_slice(&(computed ^ 0xff).to_be_bytes());
        let server = MockFetch::new(vec![Canned {
            status: 200,
            headers: vec![(
                "content-type".into(),
                "application/vnd.amazon.eventstream".into(),
            )],
            body: body_bytes,
        }]);
        let model = make_model(&server);
        let result = model
            .do_stream(&default_options(test_prompt()))
            .await
            .unwrap();
        let items: Vec<_> = result.stream.collect().await;
        let error = items
            .iter()
            .find_map(|item| item.as_ref().err())
            .expect("the stream fails");
        assert!(
            matches!(
                error,
                aimux_provider::AiMuxError::InvalidResponseData { message, .. }
                    if *message == format!(
                        "The message checksum ({computed}) did not match the expected value of {}",
                        computed ^ 0xff
                    )
            ),
            "{error:?}"
        );
    }

    /// A frame whose prelude checksum does not match fails the stream with
    /// `@smithy/eventstream-codec`'s `splitMessage` text, checked before the
    /// message checksum (amazon-bedrock-event-stream-decoder.ts:42 decodes each
    /// frame with the codec).
    #[tokio::test]
    async fn stream_prelude_checksum_mismatch_error() {
        let mut body_bytes = crate::bedrock::event_stream_decoder::encode_message(
            "event",
            "contentBlockDelta",
            r#"{"contentBlockIndex":0,"delta":{"text":"hi"}}"#,
        );
        let computed = u32::from_be_bytes(body_bytes[8..12].try_into().unwrap());
        body_bytes[8..12].copy_from_slice(&(computed ^ 0xff).to_be_bytes());
        let server = MockFetch::new(vec![Canned {
            status: 200,
            headers: vec![(
                "content-type".into(),
                "application/vnd.amazon.eventstream".into(),
            )],
            body: body_bytes,
        }]);
        let model = make_model(&server);
        let result = model
            .do_stream(&default_options(test_prompt()))
            .await
            .unwrap();
        let items: Vec<_> = result.stream.collect().await;
        let error = items
            .iter()
            .find_map(|item| item.as_ref().err())
            .expect("the stream fails");
        assert!(
            matches!(
                error,
                aimux_provider::AiMuxError::InvalidResponseData { message, .. }
                    if *message == format!(
                        "The prelude checksum specified in the message ({}) does not match the calculated CRC32 checksum ({computed})",
                        computed ^ 0xff
                    )
            ),
            "{error:?}"
        );
    }
}

mod content_block_delta_validation {
    use super::*;

    use aimux_provider::types::FinishReasonUnified;

    fn event(event_type: &str, payload: Value) -> Vec<u8> {
        create_event(event_type, &payload.to_string())
    }

    fn delta(index: u64, delta: Value) -> Vec<u8> {
        event(
            "contentBlockDelta",
            json!({ "contentBlockIndex": index, "delta": delta }),
        )
    }

    fn unreadable_tool_input() -> Vec<Vec<u8>> {
        vec![
            event(
                "contentBlockStart",
                json!({
                    "contentBlockIndex": 0,
                    "start": { "toolUse": { "toolUseId": "tool-1", "name": "lookup" } },
                }),
            ),
            delta(0, json!({ "toolUse": { "input": ["x"] } })),
            event("contentBlockStop", json!({ "contentBlockIndex": 0 })),
            event("messageStop", json!({ "stopReason": "tool_use" })),
        ]
    }

    fn is_tool_call(item: &Result<StreamPart, AiMuxError>) -> bool {
        matches!(item, Ok(StreamPart::ToolCall(_)))
    }

    /// #476: the delta fails the stream with `InvalidResponseData`, finishes
    /// it with an error and completes no tool call.
    async fn assert_refused(frames: &[Vec<u8>]) {
        let items = stream_items(&model_streaming("anthropic.test", frames)).await;
        assert!(
            items
                .iter()
                .any(|item| matches!(item, Err(AiMuxError::InvalidResponseData { .. }))),
            "{items:?}"
        );
        assert!(!items.iter().any(is_tool_call), "{items:?}");
        assert!(
            matches!(
                items.last(),
                Some(Ok(StreamPart::Finish { finish_reason, .. }))
                    if finish_reason.unified == FinishReasonUnified::Error
            ),
            "{items:?}"
        );
    }

    #[tokio::test]
    async fn a_tool_input_that_is_not_a_string_completes_no_call() {
        let frames = unreadable_tool_input();
        assert_refused(&frames).await;
        let items = stream_items(&model_streaming("anthropic.test", &frames)).await;
        assert!(
            items.iter().any(
                |item| matches!(item, Ok(StreamPart::ToolInputEnd { id, .. }) if id == "tool-1")
            ),
            "the dropped tool block is closed: {items:?}"
        );
    }

    #[tokio::test]
    async fn a_delta_without_a_known_member_is_refused() {
        for unreadable in [
            json!({ "mystery": "x" }),
            json!({ "reasoningContent": {} }),
            json!({ "reasoningContent": { "text": 5 } }),
        ] {
            assert_refused(&[
                delta(0, unreadable),
                event("contentBlockStop", json!({ "contentBlockIndex": 0 })),
                event("messageStop", json!({ "stopReason": "end_turn" })),
            ])
            .await;
        }
    }

    /// A null or differently typed member beside a known one is ignored, as
    /// the AI SDK's zod union strips the keys its matching member does not
    /// declare.
    #[tokio::test]
    async fn a_delta_with_an_extra_member_streams_the_known_one() {
        for (readable, text) in [
            (json!({ "text": "foo", "citation": null }), Some("foo")),
            (json!({ "text": 5, "citation": {} }), None),
            (
                json!({ "reasoningContent": { "text": 5, "signature": "sig" } }),
                None,
            ),
        ] {
            let parts = stream_parts(&model_streaming(
                "anthropic.test",
                &[
                    delta(0, readable),
                    event("contentBlockStop", json!({ "contentBlockIndex": 0 })),
                    event("messageStop", json!({ "stopReason": "end_turn" })),
                ],
            ))
            .await;
            assert_eq!(
                parts.last().unwrap()["finishReason"]["unified"],
                "stop",
                "{parts:?}"
            );
            if let Some(text) = text {
                assert!(
                    parts
                        .iter()
                        .any(|part| part["type"] == "text-delta" && part["delta"] == text),
                    "{parts:?}"
                );
            }
        }
    }

    /// The stream finishes at the unreadable delta: a `messageStop` is not
    /// waited for, and the frames after it, `metadata` included, are not
    /// read.
    #[tokio::test]
    async fn the_stream_finishes_at_an_unreadable_delta() {
        let mut frames = unreadable_tool_input();
        frames.truncate(2);
        frames.push(event(
            "metadata",
            json!({ "usage": { "inputTokens": 1, "outputTokens": 1, "totalTokens": 2 } }),
        ));
        frames.push(delta(1, json!({ "text": "late" })));
        assert_refused(&frames).await;
        let items = stream_items(&model_streaming("anthropic.test", &frames)).await;
        assert!(
            !items.iter().any(
                |item| matches!(item, Ok(StreamPart::TextDelta { delta, .. }) if delta == "late")
            ),
            "{items:?}"
        );
    }

    /// In strict mode the guard turns the error into the stream's end: no
    /// call and no `Finish`.
    #[tokio::test]
    async fn a_strict_stream_ends_at_an_unreadable_delta() {
        let mut options = test_options();
        options.strict_stream = Some(true);
        let items: Vec<_> = model_streaming("anthropic.test", &unreadable_tool_input())
            .do_stream(&options)
            .await
            .expect("stream starts")
            .stream
            .collect()
            .await;
        assert!(matches!(items.last(), Some(Err(_))), "{items:?}");
        assert!(!items.iter().any(is_tool_call), "{items:?}");
    }
}

mod strict_content_block_layout {
    use super::*;

    fn event(event_type: &str, payload: Value) -> Vec<u8> {
        create_event(event_type, &payload.to_string())
    }

    fn block_start(index: u64, start: Value) -> Vec<u8> {
        event(
            "contentBlockStart",
            json!({ "contentBlockIndex": index, "start": start }),
        )
    }

    fn tool_start() -> Vec<u8> {
        block_start(
            0,
            json!({ "toolUse": { "toolUseId": "tool-1", "name": "lookup" } }),
        )
    }

    fn delta(index: u64, delta: Value) -> Vec<u8> {
        event(
            "contentBlockDelta",
            json!({ "contentBlockIndex": index, "delta": delta }),
        )
    }

    fn stop(index: u64) -> Vec<u8> {
        event("contentBlockStop", json!({ "contentBlockIndex": index }))
    }

    fn end(stop_reason: &str) -> Vec<u8> {
        [
            event("messageStop", json!({ "stopReason": stop_reason })),
            event(
                "metadata",
                json!({ "usage": { "inputTokens": 1, "outputTokens": 1, "totalTokens": 2 } }),
            ),
        ]
        .concat()
    }

    /// Whether the strict stream over `frames` fails.
    async fn fails(frames: Vec<Vec<u8>>) -> bool {
        let mut options = test_options();
        options.strict_stream = Some(true);
        model_streaming("anthropic.test", &frames)
            .do_stream(&options)
            .await
            .expect("stream starts")
            .stream
            .collect::<Vec<_>>()
            .await
            .iter()
            .any(Result::is_err)
    }

    /// #475: the layouts Converse documents keep working in strict mode, and
    /// a `null` delta opens no block.
    #[tokio::test]
    async fn accepts_text_blocks_opened_by_a_start_or_a_delta() {
        let text = || delta(0, json!({ "text": "x" }));
        let tool_input = || delta(0, json!({ "toolUse": { "input": "{}" } }));
        for frames in [
            vec![block_start(0, json!({})), stop(0), end("end_turn")],
            vec![text(), stop(0), end("end_turn")],
            vec![tool_start(), tool_input(), stop(0), end("tool_use")],
            vec![delta(0, Value::Null), end("end_turn")],
        ] {
            assert!(!fails(frames).await);
        }
    }

    /// #475: a block that was not opened, a block left open and a tool call
    /// without `tool_use` fail the strict stream.
    #[tokio::test]
    async fn refuses_a_malformed_block_layout() {
        let text = || delta(0, json!({ "text": "x" }));
        let tool_input = || delta(0, json!({ "toolUse": { "input": "{}" } }));
        for (case, frames) in [
            (
                "tool delta without start",
                vec![tool_input(), stop(0), end("end_turn")],
            ),
            ("stop of an unknown index", vec![stop(5), end("end_turn")]),
            ("text block without stop", vec![text(), end("end_turn")]),
            (
                "tool block without stop",
                vec![tool_start(), tool_input(), end("tool_use")],
            ),
            (
                "tool call with end_turn",
                vec![tool_start(), tool_input(), stop(0), end("end_turn")],
            ),
            (
                "null toolUse delta alone",
                vec![
                    delta(0, json!({ "toolUse": null })),
                    stop(0),
                    end("end_turn"),
                ],
            ),
        ] {
            assert!(fails(frames).await, "{case}");
        }
    }

    /// Extra `toolUse` members (`null` or another shape) beside a valid union
    /// member are ignored in strict mode too, so a text block streams `"foo"`
    /// cleanly without firing the missing-`toolUse`-start guard.
    #[tokio::test]
    async fn ignores_extra_tool_use_members_on_a_strict_text_block() {
        let mut options = test_options();
        options.strict_stream = Some(true);
        for extra_tool_use in [Value::Null, json!(5), json!({})] {
            let frames = vec![
                delta(0, json!({ "text": "foo", "toolUse": extra_tool_use })),
                stop(0),
                end("end_turn"),
            ];
            let items: Vec<_> = model_streaming("anthropic.test", &frames)
                .do_stream(&options)
                .await
                .expect("stream starts")
                .stream
                .collect()
                .await;
            assert!(
                !items.iter().any(Result::is_err),
                "{extra_tool_use}: {items:?}"
            );
            assert!(
                items.iter().any(
                    |item| matches!(item, Ok(StreamPart::TextDelta { delta, .. }) if delta == "foo")
                ),
                "{extra_tool_use}: {items:?}"
            );
            assert!(
                !items.iter().any(|item| matches!(
                    item,
                    Ok(StreamPart::ToolInputStart { .. }
                        | StreamPart::ToolInputDelta { .. }
                        | StreamPart::ToolInputEnd { .. }
                        | StreamPart::ToolCall(_))
                )),
                "{extra_tool_use}: {items:?}"
            );
            assert!(
                matches!(
                    items.last(),
                    Some(Ok(StreamPart::Finish {
                        finish_reason: aimux_provider::types::FinishReason {
                            unified: aimux_provider::types::FinishReasonUnified::Stop,
                            ..
                        },
                        ..
                    }))
                ),
                "{extra_tool_use}: {items:?}"
            );
        }
    }
}

mod metadata_finish {
    use super::*;

    /// #477: after a `messageStop`, `metadata` finishes the stream with its
    /// usage; a frame after it is not read.
    #[tokio::test]
    async fn finishes_at_metadata_after_message_stop() {
        let event =
            |event_type: &str, payload: Value| create_event(event_type, &payload.to_string());
        let items = stream_items(&model_streaming(
            "anthropic.test",
            &[
                event(
                    "contentBlockDelta",
                    json!({ "contentBlockIndex": 0, "delta": { "text": "done" } }),
                ),
                event("contentBlockStop", json!({ "contentBlockIndex": 0 })),
                event("messageStop", json!({ "stopReason": "end_turn" })),
                event(
                    "metadata",
                    json!({ "usage": { "inputTokens": 3, "outputTokens": 5, "totalTokens": 8 } }),
                ),
                event(
                    "contentBlockDelta",
                    json!({ "contentBlockIndex": 1, "delta": { "text": "late" } }),
                ),
            ],
        ))
        .await;

        let parts: Vec<Value> = items
            .into_iter()
            .map(|item| serde_json::to_value(item.expect("stream does not throw")).unwrap())
            .collect();
        assert!(
            !parts.iter().any(|part| part["delta"] == json!("late")),
            "{parts:?}"
        );
        assert_match_object(
            parts.last().expect("a finish part"),
            &json!({
                "type": "finish",
                "finishReason": { "unified": "stop" },
                "usage": { "outputTokens": { "total": 5 } },
            }),
        );
    }
}
