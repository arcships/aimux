//! Call-layer behaviour of `generate_text` / `stream_text`, checked against
//! the AI SDK sources (ai@7.0.127) cited on each test.

use std::sync::Mutex;

use async_trait::async_trait;
use futures::StreamExt;
use serde_json::json;

use std::collections::HashMap;
use std::pin::Pin;

use futures::Stream;
use serde_json::Value;

use super::super::*;
#[allow(deprecated)]
use crate::generate_object::generate_object;
use crate::generate_text::ContentPart;
use crate::generate_text::LanguageModelUsage;
use crate::generate_text::TextStreamPart;
use crate::output::Output;
use crate::parse_tool_call::ToolCallRepair;
use crate::test_support::ScriptedModel;
use aimux_provider::AbortSignal;
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::options::CallOptions;
use aimux_provider::result::GenerateResult;
use aimux_provider::result::{GenerateContent, StreamResult};
use aimux_provider::shared::RequestInfo;
use aimux_provider::shared::ResponseInfo;
use aimux_provider::stream_part::StreamPart;
use aimux_provider::tool::RawToolCall;
use aimux_provider::tool::{Tool, ToolResult};
use aimux_provider::types::{FinishReason, InputTokenUsage, OutputTokenUsage, Usage};
use aimux_provider::types::{FinishReasonUnified, Warning};
use aimux_provider_utils::message::ModelMessage;

pub(super) fn usage(input: u32, cache_read: u32, output: u32, reasoning: u32) -> Usage {
    Usage {
        input_tokens: InputTokenUsage {
            total: Some(input),
            no_cache: Some(input - cache_read),
            cache_read: Some(cache_read),
            cache_write: None,
        },
        output_tokens: OutputTokenUsage {
            total: Some(output),
            text: Some(output - reasoning),
            reasoning: Some(reasoning),
        },
        raw: Some(serde_json::Map::from_iter([(
            "prompt_tokens".to_string(),
            json!(input),
        )])),
    }
}

fn finish(unified: FinishReasonUnified, raw: &str) -> FinishReason {
    FinishReason {
        unified,
        raw: Some(raw.to_string()),
    }
}

pub(super) fn text_stream(
    texts: &[&str],
    reason: FinishReasonUnified,
) -> Vec<Result<StreamPart, AiMuxError>> {
    let mut parts = vec![
        Ok(StreamPart::StreamStart {
            warnings: vec![Warning::Other {
                message: "careful".into(),
            }],
        }),
        Ok(StreamPart::ResponseMetadata(
            aimux_provider::types::ResponseMetadata {
                id: Some("resp-1".into()),
                timestamp: Some("2026-01-01T00:00:00.000Z".parse().unwrap()),
                model_id: Some("mock-model-2026".into()),
            },
        )),
        Ok(StreamPart::TextStart {
            id: "t1".into(),
            provider_metadata: None,
        }),
    ];
    for text in texts {
        parts.push(Ok(StreamPart::TextDelta {
            id: "t1".into(),
            delta: (*text).into(),
            provider_metadata: None,
        }));
    }
    parts.push(Ok(StreamPart::TextEnd {
        id: "t1".into(),
        provider_metadata: None,
    }));
    parts.push(Ok(StreamPart::Finish {
        finish_reason: finish(reason, "end_turn"),
        usage: usage(10, 4, 6, 2),
        provider_metadata: None,
    }));
    parts
}

pub(super) async fn collect(result: StreamTextResult) -> Vec<TextStreamPart> {
    result
        .stream
        .map(|part| part.expect("no transport error"))
        .collect()
        .await
}

pub(super) fn kind(part: &TextStreamPart) -> String {
    serde_json::to_value(part).unwrap()["type"]
        .as_str()
        .expect("a stream part is tagged by `type`")
        .to_owned()
}

fn generated(content: Vec<GenerateContent>, reason: FinishReasonUnified) -> GenerateResult {
    GenerateResult {
        structured_output_text: None,
        content,
        finish_reason: finish(reason, "stop"),
        usage: usage(10, 4, 6, 2),
        warnings: vec![Warning::Other {
            message: "careful".into(),
        }],
        provider_metadata: Some(indexmap::IndexMap::from([(
            "mock".to_string(),
            serde_json::Map::from_iter([("k".to_string(), json!(1))]),
        )])),
        request: Some(RequestInfo {
            body: Some(json!({ "model": "mock-model" })),
        }),
        response: Some(ResponseInfo {
            id: Some("resp-1".into()),
            timestamp: None,
            model_id: None,
            headers: None,
            body: Some(json!({ "id": "resp-1" })),
        }),
    }
}

fn text_content(text: &str) -> GenerateContent {
    GenerateContent::Text {
        text: text.into(),
        provider_metadata: None,
    }
}

/// stream-text-result.ts:581-607 and stream-text.ts:1855, :2830-2840,
/// :3032-3048, :3128-3134: `start`, `start-step` on the step's first chunk
/// (the provider's `stream-start` only carries warnings), the content,
/// `finish-step` with the step's response, usage, performance and finish
/// reason, then `finish` with the total usage. Text deltas carry `text`
/// (stream-text-result.ts:436-441).
#[tokio::test]
async fn the_stream_is_framed_as_the_ai_sdk_full_stream() {
    let model = ScriptedModel::streaming(text_stream(&["Hel", "lo"], FinishReasonUnified::Stop));
    let parts = collect(
        stream_text(&model, "hi", GenerateTextOptions::default())
            .await
            .unwrap(),
    )
    .await;
    let kinds: Vec<String> = parts.iter().map(kind).collect();
    assert_eq!(
        kinds,
        [
            "start",
            "start-step",
            "text-start",
            "text-delta",
            "text-delta",
            "text-end",
            "finish-step",
            "finish"
        ]
    );

    let TextStreamPart::StartStep { request, warnings } = &parts[1] else {
        unreachable!()
    };
    assert_eq!(request.body, None);
    assert_eq!(
        serde_json::to_value(warnings).unwrap(),
        json!([{ "type": "other", "message": "careful" }])
    );

    assert_eq!(
        serde_json::to_value(&parts[3]).unwrap(),
        json!({ "type": "text-delta", "id": "t1", "text": "Hel" })
    );

    let TextStreamPart::FinishStep {
        response,
        usage,
        performance,
        finish_reason,
        raw_finish_reason,
        provider_metadata,
    } = &parts[6]
    else {
        unreachable!()
    };
    assert_eq!(response.id, "resp-1");
    assert_eq!(response.model_id, "mock-model-2026");
    assert_eq!(response.timestamp.to_string(), "2026-01-01T00:00:00.000Z");
    assert_eq!(
        response.headers.as_ref().unwrap()["x-request-id"],
        "req-1".to_string()
    );
    assert_eq!(*finish_reason, FinishReasonUnified::Stop);
    assert_eq!(raw_finish_reason.as_deref(), Some("end_turn"));
    assert!(provider_metadata.is_none());
    // usage.ts:81-102: the step usage keeps the provider's raw usage.
    assert_eq!(usage.input_tokens, Some(10));
    assert_eq!(usage.input_token_details.cache_read_tokens, Some(4));
    assert_eq!(usage.input_token_details.no_cache_tokens, Some(6));
    assert_eq!(usage.output_token_details.reasoning_tokens, Some(2));
    assert_eq!(usage.total_tokens, Some(16));
    assert!(usage.raw.is_some());
    // stream-language-model-call.ts:597-624: a finished streamed call has
    // the streaming rates and the first-output timing.
    assert!(performance.time_to_first_output_ms.is_some());
    assert!(performance.output_tokens_per_second.is_some());
    assert!(performance.input_tokens_per_second.is_some());
    assert_eq!(
        performance
            .time_between_output_chunks_ms
            .map(|stats| stats.min >= 0.0),
        Some(true),
        "two output chunks give one gap"
    );
    assert!(performance.step_time_ms >= performance.response_time_ms);

    let TextStreamPart::Finish {
        finish_reason,
        raw_finish_reason,
        total_usage,
    } = &parts[7]
    else {
        unreachable!()
    };
    assert_eq!(*finish_reason, FinishReasonUnified::Stop);
    assert_eq!(raw_finish_reason.as_deref(), Some("end_turn"));
    // types/usage.ts (ai@7.1.1): a single-step sum preserves raw usage.
    assert_eq!(total_usage.total_tokens, Some(16));
    assert_eq!(total_usage.raw, usage.raw);
    assert_eq!(
        serde_json::to_value(&parts[7]).unwrap()["finishReason"],
        json!("stop")
    );
}

/// stream-text.ts:1480-1700: the consumed stream records one step from the
/// parts between `start-step` and `finish-step`; text, usage and the response
/// messages derive from it as in `generateText`.
#[tokio::test]
async fn a_consumed_stream_aggregates_its_step() {
    let model = ScriptedModel::streaming(text_stream(&["Hel", "lo"], FinishReasonUnified::Stop));
    let result = stream_text(&model, "hi", GenerateTextOptions::default())
        .await
        .unwrap()
        .consume()
        .await
        .unwrap();
    assert_eq!(result.steps().len(), 1);
    let step = result.final_step();
    assert_eq!(step.step_number, 0);
    assert!(!step.call_id.is_empty());
    assert_eq!(step.model.provider, "mock.chat");
    assert_eq!(step.model.model_id, "mock-model");
    assert_eq!(step.text(), "Hello");
    assert_eq!(step.response.id, "resp-1");
    assert_eq!(step.response.body, None);
    assert_eq!(step.request.body, None);
    assert_eq!(step.warnings.len(), 1);
    assert_eq!(result.text(), "Hello");
    assert_eq!(result.finish_reason(), FinishReasonUnified::Stop);
    assert_eq!(result.raw_finish_reason(), Some("end_turn"));
    assert_eq!(result.usage().total_tokens, Some(16));
    assert_eq!(result.output().unwrap(), &json!("Hello"));
    assert_eq!(result.response_messages().len(), 1);
}

/// generate-text.ts:1382-1401 and :1691-1808: a generated step has the
/// response-time rates but no streaming timing; the result's `usage` is the
/// total over the steps (no raw usage), the step's usage keeps it; the
/// response falls back to a generated id, the current time and the model's
/// id (:1058-1064).
#[tokio::test]
async fn generate_text_derives_its_result_from_the_step() {
    let call = RawToolCall {
        tool_call_id: "call-1".into(),
        tool_name: "weather".into(),
        input: r#"{"city":"Paris"}"#.into(),
        provider_executed: None,
        dynamic: None,
        provider_metadata: None,
    };
    let model = ScriptedModel::generating(generated(
        vec![
            text_content("Checking "),
            GenerateContent::ToolCall(call),
            text_content("the weather."),
        ],
        FinishReasonUnified::ToolCalls,
    ));
    let options = GenerateTextOptions {
        tools: Some(
            vec![Tool::Function(aimux_provider::tool::FunctionTool::new(
                "weather",
                json!({
                    "type": "object",
                    "properties": { "city": { "type": "string" } },
                    "required": ["city"],
                }),
            ))]
            .into(),
        ),
        ..GenerateTextOptions::default()
    };
    let result = generate_text(&model, "hi", options).await.unwrap();
    let step = result.final_step();
    assert_eq!(step.response.id, "resp-1");
    assert_eq!(step.response.model_id, "mock-model");
    // The call layer stamps a response without a timestamp.
    assert!(step.response.timestamp.unix_millis() > 0);
    assert_eq!(step.response.body, None);
    assert_eq!(step.performance.time_to_first_output_ms, None);
    assert_eq!(step.performance.output_tokens_per_second, None);
    assert_eq!(step.performance.time_between_output_chunks_ms, None);
    assert!(step.usage.raw.is_some());

    assert_eq!(result.text(), "Checking the weather.");
    assert_eq!(result.content().len(), 3);
    assert_eq!(result.tool_calls().len(), 1);
    assert_eq!(result.tool_calls()[0].input, json!({ "city": "Paris" }));
    assert_eq!(result.static_tool_calls().len(), 1);
    assert!(result.dynamic_tool_calls().is_empty());
    assert_eq!(result.usage().input_tokens, Some(10));
    assert_eq!(result.usage().raw, step.usage.raw);
    assert_eq!(result.warnings().len(), 1);
    assert_eq!(result.response_messages().len(), 1);
    #[allow(deprecated)]
    {
        assert_eq!(result.total_usage(), result.usage());
        assert_eq!(result.provider_metadata().unwrap()["mock"]["k"], json!(1));
        assert_eq!(result.response().id, "resp-1");
        assert_eq!(result.reasoning_text(), None);
    }
    // generate-text.ts:1599-1612: a tool-calls step is not parsed, and
    // reading the output is a NoOutputGeneratedError.
    assert!(matches!(
        result.output(),
        Err(AiMuxError::NoOutputGenerated { message, .. }) if message == "No output generated."
    ));
}

/// The serialized result carries only the stored facts. The finish reason
/// is a string and the usage is the flat `LanguageModelUsage` (usage.ts:10-67),
/// camelCase with an unknown count absent; a step is its own fields
/// (step-result.ts:138-278), camelCase.
#[tokio::test]
async fn the_result_facts_round_trip() {
    let model = ScriptedModel::generating(generated(
        vec![text_content("Hello")],
        FinishReasonUnified::Stop,
    ));
    let result = generate_text(&model, "hi", GenerateTextOptions::default())
        .await
        .unwrap();
    let wire = serde_json::to_value(&result).unwrap();
    assert_eq!(wire.as_object().unwrap().len(), 2);
    assert_eq!(wire["totalUsage"]["inputTokens"], json!(10));
    assert_eq!(
        wire["totalUsage"]["inputTokenDetails"],
        json!({ "noCacheTokens": 6, "cacheReadTokens": 4 })
    );
    assert_eq!(wire["totalUsage"]["totalTokens"], json!(16));
    assert!(wire.get("output").is_none());
    assert_eq!(wire["steps"].as_array().unwrap().len(), 1);
    let step = &wire["steps"][0];
    assert_eq!(step["stepNumber"], json!(0));
    assert_eq!(step["finishReason"], json!("stop"));
    assert_eq!(step["rawFinishReason"], json!("stop"));
    assert!(step["callId"].is_string());
    assert!(step["model"]["modelId"].is_string());
    assert!(step["response"]["modelId"].is_string());
    assert!(step["performance"]["responseTimeMs"].is_number());
    assert!(step["performance"].get("timeToFirstOutputMs").is_none());
    assert!(wire.get("raw").is_none());

    let back: GenerateTextResult = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(&back).unwrap(), wire);

    for value in [Value::Null, json!("Hello"), json!({"parsed": true})] {
        let mut explicit = wire.clone();
        explicit["output"] = value.clone();
        let result: GenerateTextResult = serde_json::from_value(explicit.clone()).unwrap();
        assert_eq!(result.output().unwrap(), &value);
        assert_eq!(serde_json::to_value(&result).unwrap(), explicit);
    }

    // NotParsed (e.g. a tool-calls step with no output spec) carries
    // `outputParsed: false` and round-trips to `Err(NoOutputGenerated)`.
    let tool_model = ScriptedModel::generating(generated(
        vec![text_content("Calling tool")],
        FinishReasonUnified::ToolCalls,
    ));
    let unparsed = generate_text(&tool_model, "hi", GenerateTextOptions::default())
        .await
        .unwrap();
    let unparsed_wire = serde_json::to_value(&unparsed).unwrap();
    assert!(unparsed_wire.get("output").is_none());
    assert_eq!(unparsed_wire["outputParsed"], json!(false));
    let unparsed_back: GenerateTextResult = serde_json::from_value(unparsed_wire.clone()).unwrap();
    assert!(matches!(
        unparsed_back.output(),
        Err(AiMuxError::NoOutputGenerated { .. })
    ));
    assert_eq!(serde_json::to_value(&unparsed_back).unwrap(), unparsed_wire);

    let mut contradictory = unparsed_wire;
    contradictory["output"] = Value::Null;
    assert!(serde_json::from_value::<GenerateTextResult>(contradictory).is_err());

    let mut no_steps = wire;
    no_steps["steps"] = json!([]);
    assert!(serde_json::from_value::<GenerateTextResult>(no_steps).is_err());
}

/// output.ts and generate-text.ts:1599-1612: the output's response format
/// goes to the model; a stop step is parsed and a parse failure fails
/// `generateText`.
#[tokio::test]
async fn generate_text_parses_the_output() {
    let object = Output::Object {
        schema: json!({
            "type": "object",
            "properties": { "name": { "type": "string" } },
            "required": ["name"],
        }),
        name: None,
        description: None,
    };
    let options = || GenerateTextOptions {
        output: Some(object.clone()),
        ..GenerateTextOptions::default()
    };
    let model = ScriptedModel::generating(generated(
        vec![text_content(r#"{"name":"Ada"}"#)],
        FinishReasonUnified::Stop,
    ));
    let result = generate_text(&model, "hi", options()).await.unwrap();
    assert_eq!(result.output().unwrap(), &json!({ "name": "Ada" }));

    let model = ScriptedModel::generating(generated(
        vec![text_content("not json")],
        FinishReasonUnified::Stop,
    ));
    let error = generate_text(&model, "hi", options()).await.unwrap_err();
    assert!(
        matches!(&error, AiMuxError::JsonParse { message, .. }
            if message.starts_with("No object generated: could not parse the response.")),
        "{error:?}"
    );

    // A length step with text is parsed too (`finishReason !== 'tool-calls'
    // && text.length > 0`).
    let model = ScriptedModel::generating(generated(
        vec![text_content(r#"{"name":"Bo"}"#)],
        FinishReasonUnified::Length,
    ));
    let result = generate_text(&model, "hi", options()).await.unwrap();
    assert_eq!(result.output().unwrap(), &json!({ "name": "Bo" }));
}

/// stream-text.ts:3419-3439: a streamed result always parses its final text,
/// and a failure only fails reading `output`.
#[tokio::test]
async fn a_stream_output_failure_only_fails_the_output() {
    let model = ScriptedModel::streaming(text_stream(&["not json"], FinishReasonUnified::Stop));
    let result = stream_text(
        &model,
        "hi",
        GenerateTextOptions {
            output: Some(Output::Json {
                name: None,
                description: None,
            }),
            ..GenerateTextOptions::default()
        },
    )
    .await
    .unwrap()
    .consume()
    .await
    .unwrap();
    assert_eq!(result.text(), "not json");
    assert!(matches!(result.output(), Err(AiMuxError::JsonParse { .. })));
    assert!(
        serde_json::to_value(&result)
            .unwrap()
            .get("output")
            .is_none()
    );
}

/// stream-text.ts:1860-1882: an aborted stream ends with an `abort` part
/// carrying the abort reason's message, and the result fails with the abort
/// when no step finished (:1724-1736).
#[tokio::test]
async fn an_aborted_stream_ends_with_an_abort_part() {
    let mut model = ScriptedModel::streaming(vec![
        Ok(StreamPart::StreamStart {
            warnings: Vec::new(),
        }),
        Ok(StreamPart::TextStart {
            id: "t1".into(),
            provider_metadata: None,
        }),
        Ok(StreamPart::TextDelta {
            id: "t1".into(),
            delta: "partial".into(),
            provider_metadata: None,
        }),
    ]);
    model.hang_after_script = true;
    let signal = AbortSignal::new();
    let result = stream_text(
        &model,
        "hi",
        GenerateTextOptions {
            abort_signal: Some(signal.clone()),
            ..GenerateTextOptions::default()
        },
    )
    .await
    .unwrap();
    let mut stream = result.stream;
    let mut kinds = Vec::new();
    while let Some(part) = stream.next().await {
        let part = part.unwrap();
        kinds.push(kind(&part));
        if matches!(part, TextStreamPart::TextDelta { .. }) {
            signal.abort();
        }
        if let TextStreamPart::Abort { reason } = &part {
            assert_eq!(reason.as_deref(), Some("request aborted"));
        }
    }
    assert_eq!(
        kinds,
        ["start", "start-step", "text-start", "text-delta", "abort"]
    );

    let mut model = ScriptedModel::streaming(vec![Ok(StreamPart::StreamStart {
        warnings: Vec::new(),
    })]);
    model.hang_after_script = true;
    let signal = AbortSignal::new();
    let result = stream_text(
        &model,
        "hi",
        GenerateTextOptions {
            abort_signal: Some(signal.clone()),
            ..GenerateTextOptions::default()
        },
    )
    .await
    .unwrap();
    signal.abort();
    assert!(matches!(
        result.consume().await,
        Err(AiMuxError::Aborted(message)) if message == "request aborted"
    ));
}

/// stream-text.ts:3015-3030: a model stream that ends without a finish chunk
/// and without output ends with a NoOutputGeneratedError part and no
/// `finish-step`; with partial output the step finishes with `other`.
#[tokio::test]
async fn an_incomplete_stream_without_output_is_an_error() {
    let model = ScriptedModel::streaming(vec![Ok(StreamPart::StreamStart {
        warnings: Vec::new(),
    })]);
    let parts = collect(
        stream_text(&model, "hi", GenerateTextOptions::default())
            .await
            .unwrap(),
    )
    .await;
    let kinds: Vec<String> = parts.iter().map(kind).collect();
    assert_eq!(kinds, ["start", "error"]);
    assert!(matches!(
        &parts[1],
        TextStreamPart::Error { error: AiMuxError::NoOutputGenerated { message, .. } }
            if message == "No output generated. The model stream ended without a finish chunk."
    ));

    let model = ScriptedModel::streaming(vec![
        Ok(StreamPart::TextStart {
            id: "t1".into(),
            provider_metadata: None,
        }),
        Ok(StreamPart::TextDelta {
            id: "t1".into(),
            delta: "partial".into(),
            provider_metadata: None,
        }),
    ]);
    let parts = collect(
        stream_text(&model, "hi", GenerateTextOptions::default())
            .await
            .unwrap(),
    )
    .await;
    let kinds: Vec<String> = parts.iter().map(kind).collect();
    assert_eq!(
        kinds,
        [
            "start",
            "start-step",
            "text-start",
            "text-delta",
            "finish-step",
            "finish"
        ]
    );
    let TextStreamPart::FinishStep {
        finish_reason,
        usage,
        performance,
        ..
    } = &parts[4]
    else {
        unreachable!()
    };
    assert_eq!(*finish_reason, FinishReasonUnified::Other);
    assert_eq!(usage, &LanguageModelUsage::default());
    // stream-text.ts:2755-2767: without a finish chunk the model call's
    // performance stays zero.
    assert_eq!(performance.response_time_ms, 0.0);
    assert_eq!(performance.time_to_first_output_ms, None);
}

/// generate-object.ts:120 deprecates `generateObject` for
/// `generateText({ output })`; the wrapper returns the AI SDK's
/// `GenerateObjectResult` fields (generate-object-result.ts:17-55).
#[tokio::test]
#[allow(deprecated)]
async fn generate_object_wraps_the_output() {
    let model = ScriptedModel::generating(generated(
        vec![text_content(r#"{"name":"Ada"}"#)],
        FinishReasonUnified::Stop,
    ));
    let result = generate_object(&model, "hi", GenerateTextOptions::default())
        .await
        .unwrap();
    assert_eq!(result.object, json!({ "name": "Ada" }));
    assert_eq!(result.finish_reason, FinishReasonUnified::Stop);
    assert_eq!(result.usage.input_tokens, Some(10));
    assert_eq!(result.response.id, "resp-1");
    assert_eq!(result.response.body, None);
    assert_eq!(result.reasoning, None);
    let wire = serde_json::to_value(&result).unwrap();
    assert!(wire.get("raw").is_none());
    assert!(wire.get("raw_finish_reason").is_none());

    let model = ScriptedModel::generating(generated(
        vec![text_content("[1,2")],
        FinishReasonUnified::Stop,
    ));
    assert!(matches!(
        generate_object(&model, "hi", GenerateTextOptions::default()).await,
        Err(AiMuxError::JsonParse { .. })
    ));
}

/// stream-text.ts:2881-2891: a `text-delta` is enqueued only when its text is
/// non-empty or it carries provider metadata.
#[tokio::test]
async fn an_empty_text_delta_is_forwarded_only_with_provider_metadata() {
    let metadata = indexmap::IndexMap::from([(
        "mock".to_string(),
        serde_json::Map::from_iter([("itemId".to_string(), json!("msg_1"))]),
    )]);
    let mut parts = text_stream(&["", "hi"], FinishReasonUnified::Stop);
    parts.insert(
        4,
        Ok(StreamPart::TextDelta {
            id: "t1".into(),
            delta: String::new(),
            provider_metadata: Some(metadata.clone()),
        }),
    );
    let model = ScriptedModel::streaming(parts);
    let result = stream_text(&model, "hi", GenerateTextOptions::default())
        .await
        .unwrap();
    let deltas: Vec<(String, bool)> = collect(result)
        .await
        .into_iter()
        .filter_map(|part| match part {
            TextStreamPart::TextDelta {
                text,
                provider_metadata,
                ..
            } => Some((text, provider_metadata.is_some())),
            _ => None,
        })
        .collect();
    assert_eq!(
        deltas,
        vec![(String::new(), true), ("hi".to_string(), false)]
    );
}

/// The stream of a model that sends `delta` with no start part
/// (stream-text.test.ts:2642-2720).
async fn missing_part_stream(delta: StreamPart) -> Vec<TextStreamPart> {
    let model = ScriptedModel::streaming(vec![
        Ok(StreamPart::ResponseMetadata(
            aimux_provider::types::ResponseMetadata {
                id: Some("id-0".into()),
                timestamp: Some("1970-01-01T00:00:00.000Z".parse().unwrap()),
                model_id: Some("mock-model-id".into()),
            },
        )),
        Ok(delta),
        Ok(StreamPart::Finish {
            finish_reason: finish(FinishReasonUnified::Stop, "stop"),
            usage: usage(3, 0, 10, 0),
            provider_metadata: None,
        }),
    ]);
    collect(
        stream_text(&model, "test-input", GenerateTextOptions::default())
            .await
            .unwrap(),
    )
    .await
}

fn has_error(stream: &[TextStreamPart], message: &str) -> bool {
    stream
        .iter()
        .any(|part| matches!(part, TextStreamPart::Error { error } if error.to_string() == message))
}

/// stream-text.test.ts:2642-2680 ("should not read Object.prototype for
/// missing text part ids"). The `Object.prototype` checks have no Rust
/// counterpart.
#[tokio::test]
async fn should_not_read_object_prototype_for_missing_text_part_ids() {
    let stream = missing_part_stream(StreamPart::TextDelta {
        id: "__proto__".into(),
        delta: "Hello".into(),
        provider_metadata: None,
    })
    .await;
    assert!(
        has_error(&stream, "text part __proto__ not found"),
        "{stream:?}"
    );
}

/// stream-text.test.ts:2682-2720 ("should not read Object.prototype for
/// missing reasoning part ids"). The `Object.prototype` checks have no Rust
/// counterpart.
#[tokio::test]
async fn should_not_read_object_prototype_for_missing_reasoning_part_ids() {
    let stream = missing_part_stream(StreamPart::ReasoningDelta {
        id: "__proto__".into(),
        delta: "Thinking...".into(),
        provider_metadata: None,
    })
    .await;
    assert!(
        has_error(&stream, "reasoning part __proto__ not found"),
        "{stream:?}"
    );
}

fn provider_result(id: &str, name: &str, result: Value, is_error: Option<bool>) -> ToolResult {
    ToolResult {
        tool_call_id: id.into(),
        tool_name: name.into(),
        result,
        is_error,
        preliminary: None,
        dynamic: Some(true),
        provider_metadata: None,
    }
}

/// convert-language-model-content.ts:87-104: a provider tool result whose
/// call is not in the response fails with `Tool call {id} not found.` unless
/// it belongs to a provider tool of that name with `supportsDeferredResults`.
#[tokio::test]
async fn generate_text_rejects_a_tool_result_without_its_call() {
    let deferred = GenerateContent::ToolResult(provider_result(
        "srv-0",
        "code_execution",
        json!({ "stdout": "2" }),
        None,
    ));
    let run = |tools: Option<Vec<Tool>>| {
        let model = ScriptedModel::generating(generated(
            vec![text_content("hi"), deferred.clone()],
            FinishReasonUnified::Stop,
        ));
        async move {
            let options = GenerateTextOptions {
                tools: tools.map(Into::into),
                ..GenerateTextOptions::default()
            };
            generate_text(&model, "hi", options).await
        }
    };
    let code_execution = |supports_deferred_results| {
        Tool::Provider(aimux_provider::tool::ProviderTool {
            id: aimux_provider::types::NamespacedKind::new("anthropic.code_execution_20250825")
                .unwrap(),
            name: "code_execution".into(),
            args: serde_json::Map::new(),
            supports_deferred_results,
        })
    };

    for tools in [None, Some(vec![code_execution(None)])] {
        let error = run(tools).await.unwrap_err();
        assert_eq!(error.to_string(), "Tool call srv-0 not found.");
    }
    let result = run(Some(vec![code_execution(Some(true))])).await.unwrap();
    assert!(result.final_step().content.iter().any(|part| matches!(
        part,
        ContentPart::ToolResult(result) if result.tool_call_id == "srv-0"
    )));
}

fn provider_call(id: &str, name: &str, input: &str) -> StreamPart {
    StreamPart::ToolCall(RawToolCall {
        tool_call_id: id.into(),
        tool_name: name.into(),
        input: input.into(),
        provider_executed: Some(true),
        dynamic: Some(true),
        provider_metadata: None,
    })
}

/// Provider tool calls, their results (one an error) and a deferred result,
/// before the step's `finish`.
fn tool_stream() -> Vec<Result<StreamPart, AiMuxError>> {
    let mut parts = text_stream(&["hi"], FinishReasonUnified::ToolCalls);
    let finish = parts.pop().unwrap();
    parts.extend([
        Ok(provider_call("srv-1", "web_search", r#"{"q":"rust"}"#)),
        Ok(StreamPart::ToolResult(provider_result(
            "srv-1",
            "web_search",
            json!([{ "url": "https://example.com" }]),
            None,
        ))),
        Ok(provider_call(
            "srv-2",
            "code_execution",
            r#"{"code":"1/0"}"#,
        )),
        Ok(StreamPart::ToolResult(provider_result(
            "srv-2",
            "code_execution",
            json!({ "error_code": "unavailable" }),
            Some(true),
        ))),
        Ok(StreamPart::ToolResult(provider_result(
            "srv-0",
            "code_execution",
            json!({ "stdout": "2" }),
            None,
        ))),
    ]);
    parts.push(finish);
    parts
}

/// stream-language-model-call.ts:760-792: a provider `tool-result` becomes a
/// `tool-result` (or, with `isError`, a `tool-error`) part with
/// `providerExecuted: true`, the chunk's `dynamic` and the input of its call
/// (`undefined` for a deferred result, whose call is not in the stream).
#[tokio::test]
async fn stream_tool_results_and_errors_follow_the_ai_sdk() {
    let model = ScriptedModel::streaming(tool_stream());
    let parts = collect(
        stream_text(&model, "hi", GenerateTextOptions::default())
            .await
            .unwrap(),
    )
    .await;
    let kinds: Vec<String> = parts.iter().map(kind).collect();
    assert_eq!(
        kinds,
        [
            "start",
            "start-step",
            "text-start",
            "text-delta",
            "text-end",
            "tool-call",
            "tool-result",
            "tool-call",
            "tool-error",
            "tool-result",
            "finish-step",
            "finish"
        ]
    );
    assert_eq!(
        serde_json::to_value(&parts[6]).unwrap(),
        json!({
            "type": "tool-result",
            "toolCallId": "srv-1",
            "toolName": "web_search",
            "input": { "q": "rust" },
            "output": [{ "url": "https://example.com" }],
            "providerExecuted": true,
            "dynamic": true,
        })
    );
    assert_eq!(
        serde_json::to_value(&parts[8]).unwrap(),
        json!({
            "type": "tool-error",
            "toolCallId": "srv-2",
            "toolName": "code_execution",
            "input": { "code": "1/0" },
            "error": { "error_code": "unavailable" },
            "providerExecuted": true,
            "dynamic": true,
        })
    );
    assert_eq!(
        serde_json::to_value(&parts[9]).unwrap(),
        json!({
            "type": "tool-result",
            "toolCallId": "srv-0",
            "toolName": "code_execution",
            "output": { "stdout": "2" },
            "providerExecuted": true,
            "dynamic": true,
        })
    );
}

/// The step content of a consumed stream keeps the provider's results and
/// error results (stream-text.ts:1529-1538 records `tool-error` parts,
/// :1648-1650 non-preliminary `tool-result` parts).
#[tokio::test]
async fn a_consumed_stream_keeps_provider_tool_results_and_errors() {
    let model = ScriptedModel::streaming(tool_stream());
    let result = stream_text(&model, "hi", GenerateTextOptions::default())
        .await
        .unwrap()
        .consume()
        .await
        .unwrap();
    let results: Vec<(&str, &str)> = result
        .final_step()
        .content
        .iter()
        .filter_map(|part| match part {
            ContentPart::ToolResult(result) => Some((result.tool_call_id.as_str(), "result")),
            ContentPart::ToolError(error) => Some((error.tool_call_id.as_str(), "error")),
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        [("srv-1", "result"), ("srv-2", "error"), ("srv-0", "result")]
    );
}

/// stream-language-model-call.ts:709-725: a client tool call that could not
/// be parsed is followed by a `tool-error` with the call's input,
/// `getErrorMessage(error)` and `dynamic: true`; an invalid provider-executed
/// call is not.
#[tokio::test]
async fn an_invalid_tool_call_is_followed_by_a_tool_error() {
    let mut parts = text_stream(&["hi"], FinishReasonUnified::ToolCalls);
    let finish = parts.pop().unwrap();
    parts.extend([
        Ok(StreamPart::ToolCall(RawToolCall {
            tool_call_id: "call-1".into(),
            tool_name: "weather".into(),
            input: r#"{"city":"Paris"}"#.into(),
            provider_executed: None,
            dynamic: None,
            provider_metadata: None,
        })),
        Ok(StreamPart::ToolCall(RawToolCall {
            tool_call_id: "srv-1".into(),
            tool_name: "web_search".into(),
            input: "{".into(),
            provider_executed: Some(true),
            dynamic: Some(true),
            provider_metadata: None,
        })),
    ]);
    parts.push(finish);
    let model = ScriptedModel::streaming(parts);
    let parts = collect(
        stream_text(&model, "hi", GenerateTextOptions::default())
            .await
            .unwrap(),
    )
    .await;
    let kinds: Vec<String> = parts.iter().map(kind).collect();
    assert_eq!(
        kinds,
        [
            "start",
            "start-step",
            "text-start",
            "text-delta",
            "text-end",
            "tool-call",
            "tool-error",
            "tool-call",
            "finish-step",
            "finish"
        ]
    );
    let TextStreamPart::ToolCall(invalid) = &parts[5] else {
        unreachable!()
    };
    assert_eq!(invalid.invalid, Some(true));
    let TextStreamPart::ToolError(error) = &parts[6] else {
        unreachable!()
    };
    assert_eq!(error.tool_call_id, "call-1");
    assert_eq!(error.tool_name, "weather");
    assert_eq!(error.input, Some(json!({ "city": "Paris" })));
    assert_eq!(
        error.error,
        json!(invalid.error.as_ref().unwrap().to_string())
    );
    assert_eq!(error.provider_executed, None);
    assert_eq!(error.dynamic, Some(true));
    let TextStreamPart::ToolCall(provider_call) = &parts[7] else {
        unreachable!()
    };
    assert_eq!(provider_call.invalid, Some(true));
}

/// stream-text.ts:1529-1538 records a `tool-error` part in the step content
/// where it arrives, so a consumed stream keeps an invalid call's tool error
/// right after the call (the generated path appends it after the content,
/// generate-text.ts:1303-1323). The response messages replay it in a tool
/// message as error text (to-response-messages.ts:158-225).
#[tokio::test]
async fn a_consumed_stream_keeps_an_invalid_calls_tool_error_in_place() {
    let mut parts = text_stream(&["hi"], FinishReasonUnified::ToolCalls);
    let finish = parts.pop().unwrap();
    // The call goes before the text, so "in place" differs from "appended".
    parts.insert(
        1,
        Ok(StreamPart::ToolCall(RawToolCall {
            tool_call_id: "call-1".into(),
            tool_name: "weather".into(),
            input: r#"{"city":"Paris"}"#.into(),
            provider_executed: None,
            dynamic: None,
            provider_metadata: None,
        })),
    );
    parts.push(finish);
    let model = ScriptedModel::streaming(parts);
    let result = stream_text(&model, "hi", GenerateTextOptions::default())
        .await
        .unwrap()
        .consume()
        .await
        .unwrap();
    let step = result.final_step();
    let kinds: Vec<&str> = step
        .content
        .iter()
        .map(|part| match part {
            ContentPart::ToolCall(_) => "ToolCall",
            ContentPart::ToolError(_) => "ToolError",
            ContentPart::Text { .. } => "Text",
            other => panic!("unexpected content {other:?}"),
        })
        .collect();
    assert_eq!(kinds, ["ToolCall", "ToolError", "Text"]);
    let ContentPart::ToolError(error) = &step.content[1] else {
        unreachable!()
    };
    assert_eq!(error.tool_call_id, "call-1");
    assert_eq!(error.dynamic, Some(true));
    let [
        ModelMessage::Assistant { .. },
        ModelMessage::Tool { content, .. },
    ] = &step.response.messages[..]
    else {
        panic!("{:#?}", step.response.messages)
    };
    let [aimux_provider::content::ToolContentPart::ToolResult(result)] = &content[..] else {
        panic!("{content:#?}")
    };
    assert_eq!(result.tool_call_id, "call-1");
    assert!(matches!(
        result.output,
        aimux_provider::content::ToolResultOutput::ErrorText { .. }
    ));
}

/// The `type` of each AI SDK `TextStreamPart`, in the union's order
/// (stream-text-result.ts:581-607).
const UPSTREAM_STREAM_PART_TYPES: [&str; 26] = [
    "text-start",
    "text-end",
    "text-delta",
    "reasoning-start",
    "reasoning-end",
    "reasoning-delta",
    "custom",
    "tool-input-start",
    "tool-input-end",
    "tool-input-delta",
    "source",
    "file",
    "reasoning-file",
    "tool-call",
    "tool-result",
    "tool-error",
    "tool-output-denied",
    "tool-approval-request",
    "tool-approval-response",
    "start-step",
    "finish-step",
    "start",
    "finish",
    "abort",
    "error",
    "raw",
];

#[test]
fn the_stream_part_set_is_the_ai_sdks() {
    let schema = schemars::schema_for!(TextStreamPart).to_value();
    let tags: Vec<_> = schema["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|variant| variant["properties"]["type"]["const"].as_str().unwrap())
        .collect();
    assert_eq!(tags, UPSTREAM_STREAM_PART_TYPES);
}

/// NP2-5 stream state: text and reasoning segments keep the position of
/// their start part while deltas update them by id, interleaved or not
/// (stream-text.ts:1540-1600); the response message replays them in that
/// order.
#[tokio::test]
async fn interleaved_segments_keep_their_start_positions() {
    let mut parts = text_stream(&[], FinishReasonUnified::Stop);
    let finish = parts.pop().unwrap();
    let _text_end = parts.pop().unwrap();
    let text = |id: &str, delta: &str| {
        Ok(StreamPart::TextDelta {
            id: id.into(),
            delta: delta.into(),
            provider_metadata: None,
        })
    };
    parts.extend([
        Ok(StreamPart::TextStart {
            id: "t2".into(),
            provider_metadata: None,
        }),
        text("t2", "B"),
        text("t1", "A"),
        Ok(StreamPart::ReasoningStart {
            id: "r1".into(),
            provider_metadata: None,
        }),
        Ok(StreamPart::ReasoningDelta {
            id: "r1".into(),
            delta: "think".into(),
            provider_metadata: None,
        }),
        text("t1", "a"),
        Ok(StreamPart::TextEnd {
            id: "t2".into(),
            provider_metadata: None,
        }),
        Ok(StreamPart::TextEnd {
            id: "t1".into(),
            provider_metadata: None,
        }),
        Ok(StreamPart::ReasoningEnd {
            id: "r1".into(),
            provider_metadata: None,
        }),
        finish,
    ]);
    let model = ScriptedModel::streaming(parts);
    let result = stream_text(&model, "hi", GenerateTextOptions::default())
        .await
        .unwrap()
        .consume()
        .await
        .unwrap();
    let content: Vec<(&str, &str)> = result
        .final_step()
        .content
        .iter()
        .map(|part| match part {
            ContentPart::Text { text, .. } => ("text", text.as_str()),
            ContentPart::Reasoning(reasoning) => ("reasoning", reasoning.text.as_str()),
            other => panic!("unexpected content {other:?}"),
        })
        .collect();
    assert_eq!(
        content,
        [("text", "Aa"), ("text", "B"), ("reasoning", "think")]
    );
    let messages = serde_json::to_value(result.response_messages()).unwrap();
    let replayed: Vec<String> = messages[0]["content"]
        .as_array()
        .unwrap()
        .iter()
        .map(|part| {
            part.as_object().unwrap()["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(replayed, ["Aa", "B", "think"]);
}

/// NP2-5 stream state: a preliminary tool result reaches the stream but not
/// the step content (stream-text.ts:1648-1650; alignment doc rule 6).
#[tokio::test]
async fn a_preliminary_tool_result_stays_out_of_the_step_content() {
    let mut parts = text_stream(&["hi"], FinishReasonUnified::Stop);
    let finish = parts.pop().unwrap();
    let mut preliminary = provider_result("srv-1", "image_generation", json!("partial"), None);
    preliminary.preliminary = Some(true);
    parts.extend([
        Ok(provider_call("srv-1", "image_generation", "{}")),
        Ok(StreamPart::ToolResult(preliminary)),
        Ok(StreamPart::ToolResult(provider_result(
            "srv-1",
            "image_generation",
            json!("final"),
            None,
        ))),
        finish,
    ]);
    let model = ScriptedModel::streaming(parts.clone());
    let streamed = collect(
        stream_text(&model, "hi", GenerateTextOptions::default())
            .await
            .unwrap(),
    )
    .await;
    let outputs: Vec<(Value, Option<bool>)> = streamed
        .iter()
        .filter_map(|part| match part {
            TextStreamPart::ToolResult(result) => Some((result.output.clone(), result.preliminary)),
            _ => None,
        })
        .collect();
    assert_eq!(
        outputs,
        [(json!("partial"), Some(true)), (json!("final"), None)]
    );

    let model = ScriptedModel::streaming(parts);
    let result = stream_text(&model, "hi", GenerateTextOptions::default())
        .await
        .unwrap()
        .consume()
        .await
        .unwrap();
    let kept: Vec<&Value> = result
        .final_step()
        .content
        .iter()
        .filter_map(|part| match part {
            ContentPart::ToolResult(result) => Some(&result.output),
            _ => None,
        })
        .collect();
    assert_eq!(kept, [&json!("final")]);
}

/// NP2-5 message replay: the same model output gives the same response
/// messages whether it was generated or streamed (generate-text.ts:1437-1455
/// and stream-text.ts build both with `toResponseMessages`).
#[tokio::test]
async fn generated_and_streamed_output_replay_the_same_messages() {
    let generated_model = ScriptedModel::generating(generated(
        vec![
            GenerateContent::Reasoning(aimux_provider::result::ReasoningOutput {
                text: "think".into(),
                provider_metadata: None,
            }),
            text_content("hi"),
            GenerateContent::ToolCall(RawToolCall {
                tool_call_id: "srv-1".into(),
                tool_name: "web_search".into(),
                input: r#"{"q":"rust"}"#.into(),
                provider_executed: Some(true),
                dynamic: Some(true),
                provider_metadata: None,
            }),
            GenerateContent::ToolResult(provider_result(
                "srv-1",
                "web_search",
                json!([{ "url": "https://example.com" }]),
                None,
            )),
        ],
        FinishReasonUnified::Stop,
    ));
    let generated = generate_text(&generated_model, "hi", GenerateTextOptions::default())
        .await
        .unwrap();

    let mut parts = text_stream(&["hi"], FinishReasonUnified::Stop);
    let finish = parts.pop().unwrap();
    parts.splice(
        2..2,
        [
            Ok(StreamPart::ReasoningStart {
                id: "r1".into(),
                provider_metadata: None,
            }),
            Ok(StreamPart::ReasoningDelta {
                id: "r1".into(),
                delta: "think".into(),
                provider_metadata: None,
            }),
            Ok(StreamPart::ReasoningEnd {
                id: "r1".into(),
                provider_metadata: None,
            }),
        ],
    );
    parts.extend([
        Ok(provider_call("srv-1", "web_search", r#"{"q":"rust"}"#)),
        Ok(StreamPart::ToolResult(provider_result(
            "srv-1",
            "web_search",
            json!([{ "url": "https://example.com" }]),
            None,
        ))),
        finish,
    ]);
    let streamed_model = ScriptedModel::streaming(parts);
    let streamed = stream_text(&streamed_model, "hi", GenerateTextOptions::default())
        .await
        .unwrap()
        .consume()
        .await
        .unwrap();

    assert_eq!(
        serde_json::to_value(streamed.response_messages()).unwrap(),
        serde_json::to_value(generated.response_messages()).unwrap()
    );
}

/// A scripted model that fetches `https://model.test/` images itself and
/// records the prompt of each call.
struct UrlModel {
    inner: ScriptedModel,
    prompts: Mutex<Vec<aimux_provider::language_model_message::LanguageModelPrompt>>,
}

#[async_trait]
impl LanguageModel for UrlModel {
    fn provider(&self) -> &str {
        self.inner.provider()
    }

    fn model_id(&self) -> &str {
        self.inner.model_id()
    }

    async fn do_generate(&self, options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        self.prompts.lock().unwrap().push(options.prompt.clone());
        self.inner.do_generate(options).await
    }

    async fn do_stream(&self, options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        self.prompts.lock().unwrap().push(options.prompt.clone());
        self.inner.do_stream(options).await
    }

    async fn supported_urls(&self) -> aimux_provider::language_model::SupportedUrls {
        aimux_provider::language_model::SupportedUrls(HashMap::from([(
            "image/*".to_owned(),
            vec![regex::Regex::new(r"^https://model\.test/").unwrap()],
        )]))
    }
}

fn url_prompt() -> Vec<ModelMessage> {
    serde_json::from_value(json!([
        { "role": "user", "content": [
            { "type": "file", "data": "https://model.test/a.png", "mediaType": "image/png" },
            { "type": "file", "data": "https://cdn.test/b.png", "mediaType": "image/png" }
        ] }
    ]))
    .unwrap()
}

/// What the model received for the two URLs of [`url_prompt`].
fn sent_files(model: &UrlModel) -> Vec<aimux_provider::shared::FileData> {
    let prompts = model.prompts.lock().unwrap();
    let [prompt] = &prompts[..] else {
        panic!("one model call: {prompts:?}")
    };
    let [aimux_provider::language_model_message::LanguageModelMessage::User { content, .. }] =
        &prompt[..]
    else {
        panic!("one user message: {prompt:?}")
    };
    content
        .iter()
        .map(|part| match part {
            aimux_provider::language_model_message::UserPart::File(file) => file.data.clone(),
            aimux_provider::language_model_message::UserPart::Text(_) => panic!("file parts only"),
        })
        .collect()
}

/// A prompt download that records its requests and downloads every URL the
/// model does not fetch itself.
fn recording_prompt_download(
    requests: std::sync::Arc<Mutex<Vec<aimux_provider::download::PlannedDownload>>>,
) -> aimux_provider::download::DownloadFunction {
    aimux_provider::download::DownloadFunction::new(
        move |planned: Vec<aimux_provider::download::PlannedDownload>| {
            requests.lock().unwrap().extend(planned.clone());
            async move {
                Ok(planned
                    .into_iter()
                    .map(|planned| {
                        (!planned.is_url_supported_by_model).then(|| {
                            aimux_provider::download::DownloadedFile {
                                data: vec![1, 2, 3],
                                media_type: None,
                            }
                        })
                    })
                    .collect())
            }
        },
    )
}

fn expected_files() -> Vec<aimux_provider::shared::FileData> {
    vec![
        aimux_provider::shared::FileData::Url {
            url: "https://model.test/a.png".into(),
            original_url: None,
        },
        aimux_provider::shared::FileData::Data {
            data: aimux_provider::shared::FileBytes::Binary(vec![1, 2, 3]),
        },
    ]
}

/// generate-text.ts:963-971 and convert-to-language-model-prompt.ts:36-55:
/// the prompt's URLs go to `experimental_download`, marked with the model's
/// `supportedUrls`; downloaded files are sent inline, the others as URLs.
#[tokio::test]
async fn generate_text_downloads_the_urls_the_model_does_not_fetch() {
    let model = UrlModel {
        inner: ScriptedModel::generating(generated(
            vec![text_content("ok")],
            FinishReasonUnified::Stop,
        )),
        prompts: Mutex::new(Vec::new()),
    };
    let requests = std::sync::Arc::new(Mutex::new(Vec::new()));
    let options = GenerateTextOptions {
        download: Some(recording_prompt_download(requests.clone())),
        ..Default::default()
    };
    generate_text(&model, url_prompt(), options).await.unwrap();
    assert_eq!(
        *requests.lock().unwrap(),
        [
            aimux_provider::download::PlannedDownload {
                url: "https://model.test/a.png".into(),
                is_url_supported_by_model: true,
            },
            aimux_provider::download::PlannedDownload {
                url: "https://cdn.test/b.png".into(),
                is_url_supported_by_model: false,
            },
        ]
    );
    assert_eq!(sent_files(&model), expected_files());
}

/// stream-text.ts:1343: `streamText` passes the same download.
#[tokio::test]
async fn stream_text_downloads_the_urls_the_model_does_not_fetch() {
    let model = UrlModel {
        inner: ScriptedModel::streaming(text_stream(&["ok"], FinishReasonUnified::Stop)),
        prompts: Mutex::new(Vec::new()),
    };
    let options = GenerateTextOptions {
        download: Some(recording_prompt_download(std::sync::Arc::default())),
        ..Default::default()
    };
    let result = stream_text(&model, url_prompt(), options).await.unwrap();
    collect(result).await;
    assert_eq!(sent_files(&model), expected_files());
}

/// Without `download`, the default downloads with the guarded download,
/// which refuses a loopback URL before the model is called.
#[tokio::test]
async fn the_default_prompt_download_is_guarded() {
    let model = UrlModel {
        inner: ScriptedModel::generating(generated(
            vec![text_content("ok")],
            FinishReasonUnified::Stop,
        )),
        prompts: Mutex::new(Vec::new()),
    };
    let prompt: Vec<ModelMessage> = serde_json::from_value(json!([
        { "role": "user", "content": [
            { "type": "file", "data": "http://127.0.0.1:9/a.png", "mediaType": "image/png" }
        ] }
    ]))
    .unwrap();
    let error = generate_text(&model, prompt, GenerateTextOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, AiMuxError::InvalidArgument { message, .. }
            if message == "download URL targets a non-public address: 127.0.0.1"),
        "{error:?}"
    );
    assert!(model.prompts.lock().unwrap().is_empty());
}

/// stream-text.ts:1725-1757: an abort after a step finished keeps the step;
/// the result resolves with the recorded step and, without a `finish` part,
/// the null total usage. Only a stream that recorded no step fails with the
/// abort (:1729-1740; `an_aborted_stream_ends_with_an_abort_part`).
#[tokio::test]
async fn an_abort_after_a_finished_step_keeps_the_step() {
    let model = ScriptedModel::streaming(text_stream(&["Hel", "lo"], FinishReasonUnified::Stop));
    let mut result = stream_text(&model, "hi", GenerateTextOptions::default())
        .await
        .unwrap();
    let mut parts: Vec<TextStreamPart> =
        std::mem::replace(&mut result.stream, Box::pin(futures::stream::empty()))
            .map(|part| part.expect("no transport error"))
            .collect()
            .await;
    // stream_text itself never lets an abort in here: Finish directly
    // follows FinishStep.
    assert!(matches!(parts.pop(), Some(TextStreamPart::Finish { .. })));
    assert!(matches!(
        parts.last(),
        Some(TextStreamPart::FinishStep { .. })
    ));
    parts.push(TextStreamPart::Abort {
        reason: Some("request aborted".into()),
    });
    result.stream = Box::pin(futures::stream::iter(parts.into_iter().map(Ok)));

    let result = result.consume().await.expect("the finished step is kept");
    assert_eq!(result.steps().len(), 1);
    assert_eq!(result.text(), "Hello");
    assert_eq!(result.usage(), &LanguageModelUsage::default());
}

/// stream-language-model-call.ts:432, :705-707, :764: both calls with a
/// repeated id are forwarded, and a provider result for that id carries the
/// input of the last one.
#[tokio::test]
async fn a_repeated_tool_call_id_resolves_to_the_last_call_in_the_stream() {
    let mut parts = text_stream(&["hi"], FinishReasonUnified::ToolCalls);
    let finish = parts.pop().unwrap();
    parts.extend([
        Ok(provider_call("srv-1", "web_search", r#"{"q":"first"}"#)),
        Ok(provider_call("srv-1", "web_search", r#"{"q":"second"}"#)),
        Ok(StreamPart::ToolResult(provider_result(
            "srv-1",
            "web_search",
            json!(["hit"]),
            None,
        ))),
    ]);
    parts.push(finish);
    let model = ScriptedModel::streaming(parts);
    let parts = collect(
        stream_text(&model, "hi", GenerateTextOptions::default())
            .await
            .unwrap(),
    )
    .await;

    let inputs: Vec<&Value> = parts
        .iter()
        .filter_map(|part| match part {
            TextStreamPart::ToolCall(call) => Some(&call.input),
            _ => None,
        })
        .collect();
    assert_eq!(
        inputs,
        [&json!({ "q": "first" }), &json!({ "q": "second" })]
    );

    let result = parts
        .iter()
        .find(|part| matches!(part, TextStreamPart::ToolResult(_)))
        .expect("the provider result");
    assert_eq!(
        serde_json::to_value(result).unwrap()["input"],
        json!({ "q": "second" })
    );
}

/// convert-language-model-content.ts:74-84: the generated content maps each
/// `tool-call` part to the first parsed call with its id, so both parts of a
/// repeated id show the first call.
#[tokio::test]
async fn a_repeated_tool_call_id_maps_to_the_first_call_when_generated() {
    let call = |input: &str| {
        GenerateContent::ToolCall(RawToolCall {
            tool_call_id: "srv-1".into(),
            tool_name: "web_search".into(),
            input: input.into(),
            provider_executed: Some(true),
            dynamic: Some(true),
            provider_metadata: None,
        })
    };
    let model = ScriptedModel::generating(generated(
        vec![call(r#"{"q":"first"}"#), call(r#"{"q":"second"}"#)],
        FinishReasonUnified::ToolCalls,
    ));
    let result = generate_text(&model, "hi", GenerateTextOptions::default())
        .await
        .unwrap();
    let inputs: Vec<&Value> = result
        .final_step()
        .content
        .iter()
        .filter_map(|part| match part {
            ContentPart::ToolCall(call) => Some(&call.input),
            _ => None,
        })
        .collect();
    assert_eq!(inputs, [&json!({ "q": "first" }), &json!({ "q": "first" })]);
}

// ─────────────────────────────────────────────────────────────────────────────
// RFC-0042 §8.1 cancellation & repair-timeout matrix
// ─────────────────────────────────────────────────────────────────────────────

struct DropFlag(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

struct GatedProviderStream {
    parts: std::collections::VecDeque<Result<StreamPart, AiMuxError>>,
    gate_after: usize,
    emitted: usize,
    gate: Option<Pin<Box<dyn std::future::Future<Output = ()> + Send>>>,
    polls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    polls_after_abort: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    abort_signal: AbortSignal,
    dropped_tx: tokio::sync::watch::Sender<bool>,
}

impl Stream for GatedProviderStream {
    type Item = Result<StreamPart, AiMuxError>;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        use std::sync::atomic::Ordering;

        if self.abort_signal.is_aborted() {
            self.polls_after_abort.fetch_add(1, Ordering::SeqCst);
        }
        self.polls.fetch_add(1, Ordering::SeqCst);
        if self.emitted >= self.gate_after
            && let Some(gate) = self.gate.as_mut()
        {
            match gate.as_mut().poll(cx) {
                std::task::Poll::Pending => return std::task::Poll::Pending,
                std::task::Poll::Ready(()) => self.gate = None,
            }
        }
        match self.parts.pop_front() {
            Some(item) => {
                self.emitted += 1;
                std::task::Poll::Ready(Some(item))
            }
            None => std::task::Poll::Ready(None),
        }
    }
}

impl Drop for GatedProviderStream {
    fn drop(&mut self) {
        let _ = self.dropped_tx.send(true);
    }
}

struct GatedStreamHandle {
    gate_tx: tokio::sync::watch::Sender<bool>,
    dropped_rx: tokio::sync::watch::Receiver<bool>,
    polls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    polls_after_abort: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

struct TrackingModel {
    supported_urls_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    generate_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    stream_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    generate_result: Option<GenerateResult>,
    stream: Mutex<Option<GatedProviderStream>>,
}

impl TrackingModel {
    fn gated(
        parts: Vec<StreamPart>,
        gate_after: usize,
        abort_signal: AbortSignal,
    ) -> (Self, GatedStreamHandle) {
        let (gate_tx, mut gate_rx) = tokio::sync::watch::channel(false);
        let (dropped_tx, dropped_rx) = tokio::sync::watch::channel(false);
        let polls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let polls_after_abort = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stream = GatedProviderStream {
            parts: parts.into_iter().map(Ok).collect(),
            gate_after,
            emitted: 0,
            gate: Some(Box::pin(async move {
                let _ = gate_rx.wait_for(|&open| open).await;
            })),
            polls: std::sync::Arc::clone(&polls),
            polls_after_abort: std::sync::Arc::clone(&polls_after_abort),
            abort_signal,
            dropped_tx,
        };
        let model = Self {
            supported_urls_calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            generate_calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            stream_calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            generate_result: None,
            stream: Mutex::new(Some(stream)),
        };
        let handle = GatedStreamHandle {
            gate_tx,
            dropped_rx,
            polls,
            polls_after_abort,
        };
        (model, handle)
    }

    fn generating(result: GenerateResult) -> Self {
        Self {
            supported_urls_calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            generate_calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            stream_calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            generate_result: Some(result),
            stream: Mutex::new(None),
        }
    }
}

#[async_trait]
impl LanguageModel for TrackingModel {
    fn provider(&self) -> &str {
        "mock.chat"
    }

    fn model_id(&self) -> &str {
        "mock-model"
    }

    async fn supported_urls(&self) -> aimux_provider::language_model::SupportedUrls {
        self.supported_urls_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        aimux_provider::language_model::SupportedUrls(HashMap::new())
    }

    async fn do_generate(&self, _options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        self.generate_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(self
            .generate_result
            .clone()
            .expect("tracking generate result"))
    }

    async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        self.stream_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let stream = self
            .stream
            .lock()
            .unwrap()
            .take()
            .expect("tracking gated stream");
        Ok(StreamResult {
            stream: Box::pin(stream),
            request: None,
            response: None,
        })
    }
}

fn weather_tool() -> Tool {
    Tool::Function(aimux_provider::tool::FunctionTool::new(
        "weather",
        json!({
            "type": "object",
            "properties": { "city": { "type": "string" } },
            "required": ["city"],
        }),
    ))
}

fn tool_input_stream_with_trailing(prefix: Vec<StreamPart>) -> Vec<StreamPart> {
    let mut parts = prefix;
    parts.extend([
        StreamPart::ToolInputEnd {
            id: "call-1".into(),
            provider_metadata: None,
        },
        StreamPart::ToolCall(RawToolCall {
            tool_call_id: "call-1".into(),
            tool_name: "weather".into(),
            input: r#"{"city":"Paris"}"#.into(),
            provider_executed: None,
            dynamic: None,
            provider_metadata: None,
        }),
        StreamPart::Finish {
            finish_reason: finish(FinishReasonUnified::ToolCalls, "tool_calls"),
            usage: usage(10, 0, 5, 0),
            provider_metadata: None,
        },
    ]);
    parts
}

fn hung_repair() -> (
    ToolCallRepair,
    std::sync::Arc<tokio::sync::Notify>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    let entered = std::sync::Arc::new(tokio::sync::Notify::new());
    let dropped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let repair = ToolCallRepair::new({
        let entered = std::sync::Arc::clone(&entered);
        let dropped = std::sync::Arc::clone(&dropped);
        move |_context| {
            let entered = std::sync::Arc::clone(&entered);
            let dropped = std::sync::Arc::clone(&dropped);
            async move {
                let _guard = DropFlag(dropped);
                entered.notify_one();
                std::future::pending::<()>().await;
                unreachable!("pending repair future must be dropped on cancel/timeout")
            }
        }
    });
    (repair, entered, dropped)
}

async fn assert_aborted_during_tool_input_deltas(
    prefix_parts: Vec<StreamPart>,
    abort_after_deltas: usize,
    expected_kinds: &[&str],
) {
    use std::sync::atomic::Ordering;

    let gate_after = prefix_parts.len();
    let all_parts = tool_input_stream_with_trailing(prefix_parts);
    let signal = AbortSignal::new();
    let (model, mut handle) = TrackingModel::gated(all_parts, gate_after, signal.clone());
    let result = stream_text(
        &model,
        "hi",
        GenerateTextOptions {
            tools: Some(vec![weather_tool()].into()),
            abort_signal: Some(signal.clone()),
            ..GenerateTextOptions::default()
        },
    )
    .await
    .unwrap();

    let mut stream = result.stream;
    let mut observed = Vec::new();
    let mut deltas_seen = 0;
    while let Some(part) = stream.next().await {
        let part = part.expect("no transport error");
        observed.push(part.clone());
        if matches!(part, TextStreamPart::ToolInputDelta { .. }) {
            deltas_seen += 1;
            if deltas_seen == abort_after_deltas {
                signal.abort();
                // Even if the provider immediately has trailing parts ready,
                // the pump must not poll the provider stream again.
                let _ = handle.gate_tx.send(true);
            }
        }
    }

    let kinds: Vec<String> = observed.iter().map(kind).collect();
    assert_eq!(kinds, expected_kinds);
    assert!(matches!(
        observed.last(),
        Some(TextStreamPart::Abort { reason: Some(reason) }) if reason == "request aborted"
    ));
    assert!(!observed.iter().any(|part| matches!(
        part,
        TextStreamPart::ToolCall(_)
            | TextStreamPart::FinishStep { .. }
            | TextStreamPart::Finish { .. }
    )));

    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        handle.dropped_rx.wait_for(|&dropped| dropped),
    )
    .await
    .expect("provider stream must drop promptly")
    .unwrap();
    tokio::task::yield_now().await;
    assert_eq!(handle.polls_after_abort.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn pre_start_abort_cancels_before_polling_the_model() {
    use std::sync::atomic::Ordering;

    let pre_aborted = AbortSignal::new();
    pre_aborted.abort();

    let (stream_model, _stream_handle) = TrackingModel::gated(
        tool_input_stream_with_trailing(vec![StreamPart::StreamStart { warnings: vec![] }]),
        0,
        pre_aborted.clone(),
    );
    let Err(stream_err) = stream_text(
        &stream_model,
        "hi",
        GenerateTextOptions {
            abort_signal: Some(pre_aborted.clone()),
            ..GenerateTextOptions::default()
        },
    )
    .await
    else {
        panic!("pre-aborted stream_text must fail");
    };
    assert!(
        matches!(stream_err, AiMuxError::Aborted(ref msg) if msg == "request aborted"),
        "{stream_err:?}"
    );
    assert_eq!(stream_model.supported_urls_calls.load(Ordering::SeqCst), 0);
    assert_eq!(stream_model.stream_calls.load(Ordering::SeqCst), 0);

    let gen_model = TrackingModel::generating(generated(
        vec![text_content("should never be generated")],
        FinishReasonUnified::Stop,
    ));
    let gen_err = generate_text(
        &gen_model,
        "hi",
        GenerateTextOptions {
            abort_signal: Some(pre_aborted.clone()),
            ..GenerateTextOptions::default()
        },
    )
    .await
    .unwrap_err();
    assert!(
        matches!(gen_err, AiMuxError::Aborted(ref msg) if msg == "request aborted"),
        "{gen_err:?}"
    );
    assert_eq!(gen_model.supported_urls_calls.load(Ordering::SeqCst), 0);
    assert_eq!(gen_model.generate_calls.load(Ordering::SeqCst), 0);

    let replay_err = generate_text_from_language_model_prompt(
        &gen_model,
        vec![aimux_provider::language_model_message::LanguageModelMessage::user_text("hi")],
        vec![ModelMessage::user("hi")],
        GenerateTextOptions {
            abort_signal: Some(pre_aborted),
            ..GenerateTextOptions::default()
        },
    )
    .await
    .unwrap_err();
    assert!(
        matches!(replay_err, AiMuxError::Aborted(ref msg) if msg == "request aborted"),
        "{replay_err:?}"
    );
    assert_eq!(gen_model.generate_calls.load(Ordering::SeqCst), 0);

    // Abort after setup returns Ok(StreamTextResult) and before the consumer polls
    // the stream at all: only `start` and `abort` are emitted, no step/finish,
    // and the provider stream is never polled.
    let signal = AbortSignal::new();
    let (model, mut handle) = TrackingModel::gated(
        tool_input_stream_with_trailing(vec![StreamPart::StreamStart { warnings: vec![] }]),
        0,
        signal.clone(),
    );
    let result = stream_text(
        &model,
        "hi",
        GenerateTextOptions {
            abort_signal: Some(signal.clone()),
            ..GenerateTextOptions::default()
        },
    )
    .await
    .unwrap();
    signal.abort();
    let _ = handle.gate_tx.send(true);
    let parts = collect(result).await;
    let kinds: Vec<String> = parts.iter().map(kind).collect();
    assert_eq!(kinds, ["start", "abort"]);
    assert!(matches!(
        &parts[1],
        TextStreamPart::Abort { reason: Some(reason) } if reason == "request aborted"
    ));
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        handle.dropped_rx.wait_for(|&dropped| dropped),
    )
    .await
    .expect("provider stream must drop promptly")
    .unwrap();
    assert_eq!(handle.polls_after_abort.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn abort_mid_tool_input_delta_emits_abort_and_stops_polling() {
    assert_aborted_during_tool_input_deltas(
        vec![
            StreamPart::StreamStart { warnings: vec![] },
            StreamPart::ToolInputStart {
                id: "call-1".into(),
                tool_name: "weather".into(),
                provider_executed: None,
                dynamic: None,
                title: None,
                provider_metadata: None,
            },
            StreamPart::ToolInputDelta {
                id: "call-1".into(),
                delta: r#"{"city":"#.into(),
                provider_metadata: None,
            },
        ],
        1,
        &[
            "start",
            "start-step",
            "tool-input-start",
            "tool-input-delta",
            "abort",
        ],
    )
    .await;
}

#[tokio::test]
async fn abort_before_tool_input_end_never_flushes_tool_call() {
    assert_aborted_during_tool_input_deltas(
        vec![
            StreamPart::StreamStart { warnings: vec![] },
            StreamPart::ToolInputStart {
                id: "call-1".into(),
                tool_name: "weather".into(),
                provider_executed: None,
                dynamic: None,
                title: None,
                provider_metadata: None,
            },
            StreamPart::ToolInputDelta {
                id: "call-1".into(),
                delta: r#"{"city":"#.into(),
                provider_metadata: None,
            },
            StreamPart::ToolInputDelta {
                id: "call-1".into(),
                delta: r#""Paris"}"#.into(),
                provider_metadata: None,
            },
        ],
        2,
        &[
            "start",
            "start-step",
            "tool-input-start",
            "tool-input-delta",
            "tool-input-delta",
            "abort",
        ],
    )
    .await;
}

fn invalid_weather_generate_result() -> GenerateResult {
    generated(
        vec![GenerateContent::ToolCall(RawToolCall {
            tool_call_id: "call-1".into(),
            tool_name: "weather".into(),
            input: "{bad".into(),
            provider_executed: None,
            dynamic: None,
            provider_metadata: None,
        })],
        FinishReasonUnified::ToolCalls,
    )
}

fn invalid_weather_tool_call_stream() -> Vec<Result<StreamPart, AiMuxError>> {
    vec![
        Ok(StreamPart::StreamStart { warnings: vec![] }),
        Ok(StreamPart::ToolInputStart {
            id: "call-1".into(),
            tool_name: "weather".into(),
            provider_executed: None,
            dynamic: None,
            title: None,
            provider_metadata: None,
        }),
        Ok(StreamPart::ToolInputDelta {
            id: "call-1".into(),
            delta: "{bad".into(),
            provider_metadata: None,
        }),
        Ok(StreamPart::ToolInputEnd {
            id: "call-1".into(),
            provider_metadata: None,
        }),
        Ok(StreamPart::ToolCall(RawToolCall {
            tool_call_id: "call-1".into(),
            tool_name: "weather".into(),
            input: "{bad".into(),
            provider_executed: None,
            dynamic: None,
            provider_metadata: None,
        })),
        Ok(StreamPart::Finish {
            finish_reason: finish(FinishReasonUnified::ToolCalls, "tool_calls"),
            usage: usage(10, 0, 5, 0),
            provider_metadata: None,
        }),
    ]
}

#[tokio::test]
async fn hung_repair_abort_cancels_generate_text_and_drops_repair_future() {
    use std::sync::atomic::Ordering;

    let model = ScriptedModel::generating(invalid_weather_generate_result());
    let signal = AbortSignal::new();
    let (repair, entered, dropped) = hung_repair();
    let options = GenerateTextOptions {
        tools: Some(vec![weather_tool()].into()),
        repair_tool_call: Some(repair),
        abort_signal: Some(signal.clone()),
        ..GenerateTextOptions::default()
    };

    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        tokio::join!(generate_text(&model, "hi", options), async {
            entered.notified().await;
            signal.abort();
        })
    })
    .await
    .expect("aborted generate_text must complete promptly");

    assert!(
        matches!(result, Err(AiMuxError::Aborted(ref msg)) if msg == "request aborted"),
        "{result:?}"
    );
    assert!(
        dropped.load(Ordering::SeqCst),
        "repair future must be dropped on abort"
    );
}

#[tokio::test]
async fn hung_repair_abort_cancels_stream_text_and_drops_repair_future() {
    use std::sync::atomic::Ordering;

    let model = ScriptedModel::streaming(invalid_weather_tool_call_stream());
    let signal = AbortSignal::new();
    let (repair, entered, dropped) = hung_repair();
    let result = stream_text(
        &model,
        "hi",
        GenerateTextOptions {
            tools: Some(vec![weather_tool()].into()),
            repair_tool_call: Some(repair),
            abort_signal: Some(signal.clone()),
            ..GenerateTextOptions::default()
        },
    )
    .await
    .unwrap();

    let (parts, ()) = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        tokio::join!(collect(result), async {
            entered.notified().await;
            signal.abort();
        })
    })
    .await
    .expect("aborted stream_text must complete promptly");

    let kinds: Vec<String> = parts.iter().map(kind).collect();
    assert_eq!(
        kinds,
        [
            "start",
            "start-step",
            "tool-input-start",
            "tool-input-delta",
            "tool-input-end",
            "abort",
        ]
    );
    assert!(matches!(
        parts.last(),
        Some(TextStreamPart::Abort { reason: Some(reason) }) if reason == "request aborted"
    ));
    assert!(
        dropped.load(Ordering::SeqCst),
        "repair future must be dropped on abort"
    );

    // Also verify `.consume()` fails with Aborted and drops the repair future.
    let model = ScriptedModel::streaming(invalid_weather_tool_call_stream());
    let signal = AbortSignal::new();
    let (repair, entered, dropped) = hung_repair();
    let result = stream_text(
        &model,
        "hi",
        GenerateTextOptions {
            tools: Some(vec![weather_tool()].into()),
            repair_tool_call: Some(repair),
            abort_signal: Some(signal.clone()),
            ..GenerateTextOptions::default()
        },
    )
    .await
    .unwrap();
    let (consumed, ()) = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        tokio::join!(result.consume(), async {
            entered.notified().await;
            signal.abort();
        })
    })
    .await
    .expect("aborted stream consume must complete promptly");
    assert!(
        matches!(consumed, Err(AiMuxError::Aborted(ref msg)) if msg == "request aborted"),
        "{consumed:?}"
    );
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test(start_paused = true)]
async fn hung_repair_respects_operation_timeout_in_generate_and_stream() {
    use std::sync::atomic::Ordering;

    for (timeout_config, expected_message) in [
        (
            aimux_provider::options::TimeoutConfiguration {
                total_ms: Some(10),
                ..Default::default()
            },
            "Total timeout of 10ms exceeded",
        ),
        (
            aimux_provider::options::TimeoutConfiguration {
                step_ms: Some(10),
                ..Default::default()
            },
            "Step timeout of 10ms exceeded",
        ),
    ] {
        let gen_model = ScriptedModel::generating(invalid_weather_generate_result());
        let (repair, _entered, dropped) = hung_repair();
        let gen_err = generate_text(
            &gen_model,
            "hi",
            GenerateTextOptions {
                tools: Some(vec![weather_tool()].into()),
                repair_tool_call: Some(repair),
                timeout: Some(timeout_config),
                ..GenerateTextOptions::default()
            },
        )
        .await
        .unwrap_err();
        assert!(
            matches!(gen_err, AiMuxError::Timeout(ref msg) if msg == expected_message),
            "{gen_err:?}"
        );
        assert!(dropped.load(Ordering::SeqCst));

        let stream_model = ScriptedModel::streaming(invalid_weather_tool_call_stream());
        let (repair, _entered, dropped) = hung_repair();
        let result = stream_text(
            &stream_model,
            "hi",
            GenerateTextOptions {
                tools: Some(vec![weather_tool()].into()),
                repair_tool_call: Some(repair),
                timeout: Some(timeout_config),
                ..GenerateTextOptions::default()
            },
        )
        .await
        .unwrap();
        let items: Vec<Result<TextStreamPart, AiMuxError>> = result.stream.collect().await;
        let ok_kinds: Vec<String> = items
            .iter()
            .filter_map(|item| item.as_ref().ok().map(kind))
            .collect();
        assert_eq!(
            ok_kinds,
            [
                "start",
                "start-step",
                "tool-input-start",
                "tool-input-delta",
                "tool-input-end",
            ]
        );
        assert!(
            matches!(items.last(), Some(Err(AiMuxError::Timeout(msg))) if msg == expected_message),
            "{items:?}"
        );
        assert!(dropped.load(Ordering::SeqCst));
    }
}

#[tokio::test]
async fn consumer_drop_mid_tool_input_delta_stops_pump_cleanly() {
    use std::sync::atomic::Ordering;

    let prefix = vec![
        StreamPart::StreamStart { warnings: vec![] },
        StreamPart::ToolInputStart {
            id: "call-1".into(),
            tool_name: "weather".into(),
            provider_executed: None,
            dynamic: None,
            title: None,
            provider_metadata: None,
        },
        StreamPart::ToolInputDelta {
            id: "call-1".into(),
            delta: r#"{"city":"#.into(),
            provider_metadata: None,
        },
    ];
    let gate_after = prefix.len();
    let all_parts = tool_input_stream_with_trailing(prefix);
    let signal = AbortSignal::new();
    let (model, mut handle) = TrackingModel::gated(all_parts, gate_after, signal);
    let mut result = stream_text(
        &model,
        "hi",
        GenerateTextOptions {
            tools: Some(vec![weather_tool()].into()),
            ..GenerateTextOptions::default()
        },
    )
    .await
    .unwrap();

    let mut observed_kinds = Vec::new();
    while let Some(part) = result.stream.next().await {
        let part = part.expect("no transport error");
        observed_kinds.push(kind(&part));
        if matches!(part, TextStreamPart::ToolInputDelta { .. }) {
            break;
        }
    }
    assert_eq!(
        observed_kinds,
        [
            "start",
            "start-step",
            "tool-input-start",
            "tool-input-delta"
        ]
    );
    let polls_at_drop = handle.polls.load(Ordering::SeqCst);
    drop(result);

    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        handle.dropped_rx.wait_for(|&dropped| dropped),
    )
    .await
    .expect("pump must drop provider stream after consumer drop")
    .unwrap();
    let _ = handle.gate_tx.send(true);
    tokio::task::yield_now().await;
    assert_eq!(handle.polls.load(Ordering::SeqCst), polls_at_drop);
}

#[tokio::test(start_paused = true)]
async fn consumer_polling_after_deadline_delivers_sync_tool_call_but_times_out_hung_repair() {
    use std::sync::atomic::Ordering;

    for timeout_config in [
        aimux_provider::options::TimeoutConfiguration {
            total_ms: Some(10),
            ..Default::default()
        },
        aimux_provider::options::TimeoutConfiguration {
            step_ms: Some(10),
            ..Default::default()
        },
    ] {
        // Provider delivers a valid ToolCall + Finish before the deadline expires,
        // so the pump exits cleanly. Even if the consumer polls past deadline.at,
        // synchronous parse_tool_call must succeed without a spurious Timeout.
        let sync_parts = tool_input_stream_with_trailing(vec![
            StreamPart::StreamStart { warnings: vec![] },
            StreamPart::ToolInputStart {
                id: "call-1".into(),
                tool_name: "weather".into(),
                provider_executed: None,
                dynamic: None,
                title: None,
                provider_metadata: None,
            },
            StreamPart::ToolInputDelta {
                id: "call-1".into(),
                delta: r#"{"city":"Paris"}"#.into(),
                provider_metadata: None,
            },
        ]);
        let gate_after = sync_parts.len();
        let (sync_model, mut sync_handle) =
            TrackingModel::gated(sync_parts, gate_after, AbortSignal::new());
        let sync_result = stream_text(
            &sync_model,
            "hi",
            GenerateTextOptions {
                tools: Some(vec![weather_tool()].into()),
                timeout: Some(timeout_config),
                ..GenerateTextOptions::default()
            },
        )
        .await
        .unwrap();

        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            sync_handle.dropped_rx.wait_for(|&dropped| dropped),
        )
        .await
        .expect("pump must consume buffered Finish and exit before deadline")
        .unwrap();
        tokio::time::advance(std::time::Duration::from_millis(50)).await;

        let consumed = sync_result
            .consume()
            .await
            .expect("buffered sync tool call polled after deadline must succeed");
        assert_eq!(consumed.tool_calls().len(), 1);
        assert_eq!(consumed.tool_calls()[0].tool_name, "weather");
        assert_eq!(consumed.tool_calls()[0].input, json!({ "city": "Paris" }));

        // With an invalid ToolCall and a pending async repair_tool_call polled
        // past deadline.at, the expired deadline must still cancel the repair.
        let repair_parts: Vec<StreamPart> = invalid_weather_tool_call_stream()
            .into_iter()
            .map(Result::unwrap)
            .collect();
        let repair_gate_after = repair_parts.len();
        let (repair_model, mut repair_handle) =
            TrackingModel::gated(repair_parts, repair_gate_after, AbortSignal::new());
        let (repair, _entered, dropped) = hung_repair();
        let repair_result = stream_text(
            &repair_model,
            "hi",
            GenerateTextOptions {
                tools: Some(vec![weather_tool()].into()),
                repair_tool_call: Some(repair),
                timeout: Some(timeout_config),
                ..GenerateTextOptions::default()
            },
        )
        .await
        .unwrap();

        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            repair_handle.dropped_rx.wait_for(|&dropped| dropped),
        )
        .await
        .expect("pump must consume buffered Finish and exit before deadline")
        .unwrap();
        tokio::time::advance(std::time::Duration::from_millis(50)).await;

        let err = repair_result.consume().await.unwrap_err();
        assert!(matches!(err, AiMuxError::Timeout(_)), "{err:?}");
        assert!(dropped.load(Ordering::SeqCst));
    }
}

#[tokio::test]
async fn include_controls_body_echoes_without_removing_metadata() {
    for (include, request, response) in [
        (None, false, false),
        (Some(IncludeOptions::default()), false, false),
        (
            Some(IncludeOptions {
                request_body: Some(true),
                response_body: None,
            }),
            true,
            false,
        ),
        (
            Some(IncludeOptions {
                request_body: None,
                response_body: Some(true),
            }),
            false,
            true,
        ),
        (
            Some(IncludeOptions {
                request_body: Some(true),
                response_body: Some(true),
            }),
            true,
            true,
        ),
    ] {
        let options = GenerateTextOptions {
            include,
            ..Default::default()
        };
        let generating = ScriptedModel::generating(generated(
            vec![text_content("hi")],
            FinishReasonUnified::Stop,
        ));
        let streaming = ScriptedModel::streaming(text_stream(&["hi"], FinishReasonUnified::Stop));
        let generated = generate_text(&generating, "hi", options.clone())
            .await
            .unwrap();
        let streamed = stream_text(&streaming, "hi", options).await.unwrap();
        assert_eq!(streamed.request_body.is_some(), request);
        for result in [generated, streamed.consume().await.unwrap()] {
            let wire = serde_json::to_value(&result).unwrap();
            assert_eq!(wire.as_object().unwrap().len(), 2);
            assert!(wire.get("totalUsage").is_some());
            let step = &wire["steps"][0];
            assert_eq!(
                step["request"].get("body"),
                request.then(|| json!({"model": "mock-model"})).as_ref()
            );
            assert_eq!(
                step["response"].get("body"),
                response.then(|| json!({"id": "resp-1"})).as_ref()
            );
            assert_eq!(step["response"]["id"], "resp-1");
            assert_eq!(result.text(), "hi");
            assert_eq!(result.output().unwrap(), "hi");
            let round_trip: GenerateTextResult = serde_json::from_value(wire).unwrap();
            assert_eq!(round_trip.output().unwrap(), "hi");
        }
    }
}

/// `language-model-v4-stream-part.ts` (`9754014925`): a `ping` keeps the
/// connection alive and is not content: it is not forwarded, does not start a
/// step, and does not disturb the text stream.
#[tokio::test]
async fn a_ping_is_absorbed_without_becoming_output() {
    let mut parts = text_stream(&["hel", "lo"], FinishReasonUnified::Stop);
    parts.insert(2, Ok(StreamPart::Ping));
    parts.insert(5, Ok(StreamPart::Ping));
    let model = ScriptedModel::streaming(parts);
    let result = stream_text(&model, "hi", GenerateTextOptions::default())
        .await
        .unwrap();
    let collected = collect(result).await;
    assert!(
        collected
            .iter()
            .all(|part| kind(part) != "ping" && kind(part) != "error"),
        "{collected:#?}"
    );
    let text: String = collected
        .iter()
        .filter_map(|part| match part {
            TextStreamPart::TextDelta { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "hello");
    assert!(matches!(
        collected.last(),
        Some(TextStreamPart::Finish {
            finish_reason: FinishReasonUnified::Stop,
            ..
        })
    ));
}

/// `language-model-v4-generate-result.ts` (`547534798c`): a JSON output parses
/// `structuredOutputText` while the step keeps every text part.
#[tokio::test]
async fn structured_output_text_is_parsed_for_a_json_output() {
    let object = Output::Object {
        schema: json!({
            "type": "object",
            "properties": { "a": { "type": "number" } },
            "required": ["a"],
        }),
        name: None,
        description: None,
    };
    let mut result = generated(
        vec![
            text_content(r#"draft {"a":1}"#),
            text_content(r#"final {"a":2}"#),
        ],
        FinishReasonUnified::Stop,
    );
    result.structured_output_text = Some(r#"{"a":2}"#.into());
    let model = ScriptedModel::generating(result);
    let options = GenerateTextOptions {
        output: Some(object),
        ..GenerateTextOptions::default()
    };
    let generated = generate_text(&model, "hi", options).await.unwrap();
    assert_eq!(generated.output().unwrap(), &json!({ "a": 2 }));
    assert_eq!(
        generated.text(),
        r#"draft {"a":1}final {"a":2}"#,
        "the step text is unchanged"
    );
}
