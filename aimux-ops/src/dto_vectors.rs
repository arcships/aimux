//! Rust oracle for the fixture-derived DTO vectors.
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

fn round_trip<T: Serialize + DeserializeOwned>(value: Value) -> Result<Value, serde_json::Error> {
    serde_json::to_value(serde_json::from_value::<T>(value)?)
}

#[test]
fn dto_vectors_round_trip_through_rust() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../contract-tests/dto");
    let index: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("index.json")).unwrap()).unwrap();
    let manifest = crate::manifest::manifest();
    let known: std::collections::BTreeSet<_> = ["input", "output"]
        .into_iter()
        .flat_map(|direction| {
            manifest["typeDefs"][direction]
                .as_object()
                .unwrap()
                .keys()
                .cloned()
        })
        .collect();
    let mut files = std::collections::BTreeSet::new();
    for entry in index.as_array().unwrap() {
        let name = entry["type"].as_str().unwrap();
        assert!(
            known.contains(name)
                || name
                    .strip_suffix("Input")
                    .is_some_and(|base| known.contains(base)),
            "unreachable vector type {name}"
        );
        let file = entry["file"].as_str().unwrap();
        assert!(files.insert(file), "duplicate vector {file}");
        assert!(
            std::path::Path::new(file)
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_))),
            "unsafe vector {file}"
        );
        let value: Value =
            serde_json::from_str(&std::fs::read_to_string(root.join(file)).unwrap()).unwrap();
        let result = match entry["type"].as_str().unwrap() {
            "HandleIdInput" => round_trip::<crate::HandleId>(value.clone()),
            "AiMuxErrorInput" => round_trip::<aimux_provider::error::AiMuxError>(value.clone()),
            "ContentPartInput" => {
                round_trip::<aimux_core::generate_text::ContentPart>(value.clone())
            }
            "LanguageModelUsageInput" => {
                round_trip::<aimux_core::generate_text::LanguageModelUsage>(value.clone())
            }
            "StepResponseInput" => {
                round_trip::<aimux_core::step_result::StepResponse>(value.clone())
            }
            "ToolCallInput" => round_trip::<aimux_core::generate_text::ToolCall>(value.clone()),
            "AiMuxError" => round_trip::<aimux_provider::error::AiMuxError>(value.clone()),
            "AssistantContent" => {
                round_trip::<aimux_provider_utils::message::AssistantContent>(value.clone())
            }
            "AssistantContentPart" => {
                round_trip::<aimux_provider::content::AssistantContentPart>(value.clone())
            }
            "AudioData" => round_trip::<aimux_provider::speech_model::AudioData>(value.clone()),
            "AudioInput" => {
                round_trip::<aimux_provider::transcription_model::AudioInput>(value.clone())
            }
            "ContentPart" => round_trip::<aimux_core::generate_text::ContentPart>(value.clone()),
            "DecideOptions" => round_trip::<aimux_core::decide::DecideOptions>(value.clone()),
            "DecideUsage" => round_trip::<aimux_core::decide::DecideUsage>(value.clone()),
            "DecisionBooleanCriteria" => {
                round_trip::<aimux_provider::decision_model::DecisionBooleanCriteria>(value.clone())
            }
            "DecisionInput" => {
                round_trip::<aimux_provider::decision_model::DecisionInput>(value.clone())
            }
            "DecisionQuestion" => {
                round_trip::<aimux_provider::decision_model::DecisionQuestion>(value.clone())
            }
            "DecisionRounding" => {
                round_trip::<aimux_provider::decision_model::DecisionRounding>(value.clone())
            }
            "DecisionState" => {
                round_trip::<aimux_provider::decision_model::DecisionState>(value.clone())
            }
            "DecisionStatePart" => {
                round_trip::<aimux_provider::decision_model::DecisionStatePart>(value.clone())
            }
            "EmbeddingCallOptions" => {
                round_trip::<aimux_provider::embedding_model::EmbeddingCallOptions>(value.clone())
            }
            "EmbeddingResponse" => {
                round_trip::<aimux_provider::embedding_model::EmbeddingResponse>(value.clone())
            }
            "EmbeddingUsage" => {
                round_trip::<aimux_provider::embedding_model::EmbeddingUsage>(value.clone())
            }
            "ErrorEnvelope" => round_trip::<crate::ErrorEnvelope>(value.clone()),
            "FileBytes" => round_trip::<aimux_provider::shared::FileBytes>(value.clone()),
            "FileData" => round_trip::<aimux_provider::shared::FileData>(value.clone()),
            "FilePartData" => round_trip::<aimux_provider::content::FilePartData>(value.clone()),
            "FinishReasonUnified" => {
                round_trip::<aimux_provider::types::FinishReasonUnified>(value.clone())
            }
            "GenerateContent" => {
                round_trip::<aimux_provider::result::GenerateContent>(value.clone())
            }
            "GenerateObjectResponse" => {
                round_trip::<aimux_core::generate::GenerateObjectResponse>(value.clone())
            }
            "GenerateObjectResult" => {
                round_trip::<aimux_core::generate::GenerateObjectResult>(value.clone())
            }
            "GenerateTextOptions" => {
                round_trip::<aimux_core::generate::GenerateTextOptions>(value.clone())
            }
            "GenerateTextResult" => {
                round_trip::<aimux_core::generate::GenerateTextResult>(value.clone())
            }
            "Recording" => round_trip::<aimux_devtools::recording::Recording>(value.clone()),
            "TraceRecord" => round_trip::<aimux_devtools::trace::TraceRecord>(value.clone()),
            "GeneratedFile" => {
                round_trip::<aimux_core::generate_text::GeneratedFile>(value.clone())
            }
            "GeneratedFileData" => {
                round_trip::<aimux_provider::shared::GeneratedFileData>(value.clone())
            }
            "HandleId" => round_trip::<crate::HandleId>(value.clone()),
            "ImageFile" => round_trip::<aimux_provider::image_model::ImageFile>(value.clone()),
            "ImageFileData" => {
                round_trip::<aimux_provider::image_model::ImageFileData>(value.clone())
            }
            "ImageOutputs" => {
                round_trip::<aimux_provider::image_model::ImageOutputs>(value.clone())
            }
            "ImageResponse" => {
                round_trip::<aimux_provider::image_model::ImageResponse>(value.clone())
            }
            "ImageResult" => round_trip::<aimux_provider::image_model::ImageResult>(value.clone()),
            "ImageUsage" => round_trip::<aimux_provider::image_model::ImageUsage>(value.clone()),
            "InputTokenDetails" => {
                round_trip::<aimux_core::generate_text::InputTokenDetails>(value.clone())
            }
            "LanguageModelFile" => {
                round_trip::<aimux_provider::result::LanguageModelFile>(value.clone())
            }
            "LanguageModelUsage" => {
                round_trip::<aimux_core::generate_text::LanguageModelUsage>(value.clone())
            }
            "LanguageModelV4ToolChoice" => {
                round_trip::<aimux_provider::tool::LanguageModelV4ToolChoice>(value.clone())
            }
            "ModelCost" => {
                round_trip::<aimux_provider_utils::model_catalogue::ModelCost>(value.clone())
            }
            "ModelLimits" => round_trip::<aimux_provider::provider::ModelLimits>(value.clone()),
            "ModelMessage" => {
                round_trip::<aimux_provider_utils::message::ModelMessage>(value.clone())
            }
            "ModelModalities" => {
                round_trip::<aimux_provider_utils::model_catalogue::ModelModalities>(value.clone())
            }
            "ModelPrompt" => {
                round_trip::<aimux_provider_utils::message::ModelPrompt>(value.clone())
            }
            "NamespacedKind" => round_trip::<aimux_provider::types::NamespacedKind>(value.clone()),
            "OperationNextParams" => {
                round_trip::<crate::ops::operation::OperationNextParams>(value.clone())
            }
            "Output" => round_trip::<aimux_core::output::Output>(value.clone()),
            "OutputTokenDetails" => {
                round_trip::<aimux_core::generate_text::OutputTokenDetails>(value.clone())
            }
            "RawToolCall" => round_trip::<aimux_provider::tool::RawToolCall>(value.clone()),
            "ReasoningFilePartData" => {
                round_trip::<aimux_provider::content::ReasoningFilePartData>(value.clone())
            }
            "ReasoningOutput" => {
                round_trip::<aimux_provider::result::ReasoningOutput>(value.clone())
            }
            "ReasoningPart" => {
                round_trip::<aimux_core::generate_text::ReasoningPart>(value.clone())
            }
            "RequestInfo" => round_trip::<aimux_provider::shared::RequestInfo>(value.clone()),
            "RerankingRank" => {
                round_trip::<aimux_provider::reranking_model::RerankingRank>(value.clone())
            }
            "RerankingResponse" => {
                round_trip::<aimux_provider::reranking_model::RerankingResponse>(value.clone())
            }
            "RerankingResult" => {
                round_trip::<aimux_provider::reranking_model::RerankingResult>(value.clone())
            }
            "ResponseInfo" => round_trip::<aimux_provider::shared::ResponseInfo>(value.clone()),
            "RuntimeModel" => round_trip::<aimux_provider::provider::RuntimeModel>(value.clone()),
            "SearchResponse" => {
                round_trip::<aimux_provider::search_model::SearchResponse>(value.clone())
            }
            "SearchResult" => {
                round_trip::<aimux_provider::search_model::SearchResult>(value.clone())
            }
            "SearchResultItem" => {
                round_trip::<aimux_provider::search_model::SearchResultItem>(value.clone())
            }
            "SpeechCallOptions" => {
                round_trip::<aimux_provider::speech_model::SpeechCallOptions>(value.clone())
            }
            "SpeechResult" => {
                round_trip::<aimux_provider::speech_model::SpeechResult>(value.clone())
            }
            "SpeechRequest" => {
                round_trip::<aimux_provider::speech_model::SpeechRequest>(value.clone())
            }
            "SpeechResponse" => {
                round_trip::<aimux_provider::speech_model::SpeechResponse>(value.clone())
            }
            "StepModel" => round_trip::<aimux_core::step_result::StepModel>(value.clone()),
            "StepResponse" => round_trip::<aimux_core::step_result::StepResponse>(value.clone()),
            "StepResponseMetadata" => {
                round_trip::<aimux_core::step_result::StepResponseMetadata>(value.clone())
            }
            "StreamFrame" => round_trip::<crate::StreamFrame>(value.clone()),
            "TextStreamPart" => {
                round_trip::<aimux_core::generate_text::TextStreamPart>(value.clone())
            }
            "TimeoutConfiguration" => {
                round_trip::<aimux_provider::options::TimeoutConfiguration>(value.clone())
            }
            "Timestamp" => round_trip::<aimux_provider::timestamp::Timestamp>(value.clone()),
            "Tool" => round_trip::<aimux_provider::tool::Tool>(value.clone()),
            "ToolCall" => round_trip::<aimux_core::generate_text::ToolCall>(value.clone()),
            "ToolChoice" => round_trip::<aimux_core::prompt::ToolChoice>(value.clone()),
            "ToolContentPart" => {
                round_trip::<aimux_provider::content::ToolContentPart>(value.clone())
            }
            "ToolResultContentPart" => {
                round_trip::<aimux_provider::content::ToolResultContentPart>(value.clone())
            }
            "ToolResultFileId" => {
                round_trip::<aimux_provider::content::ToolResultFileId>(value.clone())
            }
            "ToolResultOutput" => {
                round_trip::<aimux_provider::content::ToolResultOutput>(value.clone())
            }
            "TranscriptionRequest" => round_trip::<
                aimux_provider::transcription_model::TranscriptionRequest,
            >(value.clone()),
            "TranscriptionResponse" => round_trip::<
                aimux_provider::transcription_model::TranscriptionResponse,
            >(value.clone()),
            "TranscriptionResult" => round_trip::<
                aimux_provider::transcription_model::TranscriptionResult,
            >(value.clone()),
            "TranscriptionSegment" => round_trip::<
                aimux_provider::transcription_model::TranscriptionSegment,
            >(value.clone()),
            "TranscriptionStreamPart" => round_trip::<
                aimux_provider::transcription_model::TranscriptionStreamPart,
            >(value.clone()),
            "UploadFileData" => {
                round_trip::<aimux_provider::files_model::UploadFileData>(value.clone())
            }
            "UploadFileResult" => {
                round_trip::<aimux_provider::files_model::UploadFileResult>(value.clone())
            }
            "UserContent" => {
                round_trip::<aimux_provider_utils::message::UserContent>(value.clone())
            }
            "UserContentPart" => {
                round_trip::<aimux_provider::content::UserContentPart>(value.clone())
            }
            "VideoData" => round_trip::<aimux_provider::video_model::VideoData>(value.clone()),
            "VideoFile" => round_trip::<aimux_provider::video_model::VideoFile>(value.clone()),
            "VideoFileData" => {
                round_trip::<aimux_provider::video_model::VideoFileData>(value.clone())
            }
            "VideoPollOptions" => {
                round_trip::<aimux_provider::video_model::VideoPollOptions>(value.clone())
            }
            "VideoResponse" => {
                round_trip::<aimux_provider::video_model::VideoResponse>(value.clone())
            }
            "VideoResult" => round_trip::<aimux_provider::video_model::VideoResult>(value.clone()),
            "Warning" => round_trip::<aimux_provider::types::Warning>(value.clone()),
            name => panic!("unregistered vector type {name}: {file}"),
        };
        if entry["expectError"].as_bool().unwrap_or(false) {
            assert!(
                result.is_err(),
                "{file}: expected error on negative vector, got {result:?}"
            );
            continue;
        }
        let result = result.unwrap_or_else(|error| panic!("{file}: {error}"));
        let expected = entry["expect"].as_str().map_or(value, |file| {
            assert!(
                std::path::Path::new(file)
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)))
            );
            serde_json::from_str(&std::fs::read_to_string(root.join(file)).unwrap()).unwrap()
        });
        assert_eq!(result, expected, "{file}");
    }
}

/// Keep realistic business vectors tied to Rust serialization, including compact
/// result facts. Set UPDATE_DTO_VECTORS=1 to refresh these files.
#[test]
fn business_vectors_match_rust_serialization() {
    use aimux_core::generate::GenerateTextResult;
    use aimux_devtools::recording::{
        CapturePolicy, Captured, CompletionReason, Exchange, ExchangeBoundary, ExchangeRequest,
        ExchangeResponse, ExchangeTerminal, ExchangeTiming, InputRecord, ModelCallRecord,
        ModelCallRef, OutcomeRecord, RECORDING_SCHEMA, RecordedExchangePhase, RecordedHeader,
        RecordedModel, RecordedModelRef, Recording, RecordingOperation, RecordingTarget,
        Replayability, ResponseChunk,
    };
    use aimux_devtools::trace::TraceRecord;
    use aimux_provider::options::CallOptions;
    use aimux_providers::exchange_policy;
    use base64::Engine;
    use serde_json::json;

    let usage = json!({"inputTokens": 12, "outputTokens": 3, "totalTokens": 15,
        "inputTokenDetails": {"noCacheTokens": 12}, "outputTokenDetails": {"textTokens": 3}});
    let result: GenerateTextResult = serde_json::from_value(json!({
        "steps": [{
            "callId": "call-dto-1", "stepNumber": 0,
            "model": {"provider": "openai.chat", "modelId": "gpt-4o"},
            "content": [{"type": "text", "text": "Hello, world!"}],
            "finishReason": "stop", "rawFinishReason": "stop", "usage": usage,
            "performance": {"effectiveOutputTokensPerSecond": 12.0,
                "effectiveTotalTokensPerSecond": 60.0, "stepTimeMs": 260.0,
                "responseTimeMs": 250.0, "toolExecutionMs": {}},
            "request": {"body": null},
            "response": {"id": "resp-dto-1", "modelId": "gpt-4o",
                "timestamp": "2026-01-01T00:00:00.000Z",
                "messages": [{"role": "assistant", "content": [{"type": "text", "text": "Hello, world!"}]}]},
            "providerMetadata": {"openai": {"serviceTier": "default", "opaque": null}}
        }], "totalUsage": usage
    })).unwrap();
    let cassette: Value = serde_json::from_str(include_str!(
        "../../aimux-providers/tests/cassettes/openai/completions_api_agent_prompt.json"
    ))
    .unwrap();
    let options: CallOptions = serde_json::from_value(json!({
        "prompt": [{"role": "user", "content": [{"type": "text", "text": "Hi"}]}]
    }))
    .unwrap();
    let mut recording = Recording {
        schema: RECORDING_SCHEMA,
        call_id: "call-dto-1".into(),
        recorded_at: "2026-01-01T00:00:00.000Z".into(),
        operation: RecordingOperation::LanguageModel,
        target: RecordingTarget {
            model_ref: Some(RecordedModelRef {
                namespace: String::new(),
                key: "openai".into(),
                method: "chat".into(),
                model_id: "gpt-4o".into(),
            }),
            model: RecordedModel {
                provider: "openai.chat".into(),
                model_id: "gpt-4o".into(),
            },
        },
        session_id: Some("session-dto".into()),
        session_step: Some(0),
        capture_policy: CapturePolicy::Payload,
        input: Captured::Captured {
            value: InputRecord::from_call_options(&options),
        },
        model_calls: vec![ModelCallRecord {
            seq: 0,
            attempt: 1,
            parent: None,
            step_label: None,
            model: RecordedModel {
                provider: "openai.chat".into(),
                model_id: "gpt-4o".into(),
            },
        }],
        exchanges: vec![Exchange {
            exchange_id: "0.1.1".into(),
            phase: RecordedExchangePhase::Model,
            model_call: ModelCallRef { seq: 0, attempt: 1 },
            exchange_index: 1,
            boundary: ExchangeBoundary::TransportLeaf,
            request: ExchangeRequest {
                method: "POST".into(),
                url: "https://api.openai.com/v1/chat/completions".into(),
                headers: vec![
                    RecordedHeader {
                        name: "authorization".into(),
                        value: None,
                    },
                    RecordedHeader {
                        name: "content-type".into(),
                        value: Some("application/json".into()),
                    },
                ],
                body: Captured::Captured {
                    value: base64::engine::general_purpose::STANDARD
                        .encode(serde_json::to_vec(&cassette["request"]["body"]).unwrap()),
                },
            },
            response: Some(ExchangeResponse {
                status: 200,
                headers: vec![RecordedHeader {
                    name: "content-type".into(),
                    value: Some("application/json".into()),
                }],
            }),
            chunks: Captured::Captured {
                value: vec![ResponseChunk {
                    offset_us: 125_000,
                    data: base64::engine::general_purpose::STANDARD
                        .encode(cassette["response"]["body"].as_str().unwrap().as_bytes()),
                }],
            },
            timing: ExchangeTiming {
                response_head_offset_us: Some(125_000),
                terminal_offset_us: Some(250_000),
            },
            terminal: Some(ExchangeTerminal::Completed {
                by: CompletionReason::Eof,
            }),
            truncated: None,
        }],
        outcome: OutcomeRecord::success(result.finish_reason(), result.usage()),
        complete: true,
        transport_closed: true,
        replayability: Replayability::default(),
    };
    recording.replayability = recording.replayability(exchange_policy);
    let trace: TraceRecord = serde_json::from_value(json!({
        "provider": "openai", "model": "gpt-4o", "callId": "call-dto-1",
        "requestId": "req-dto-1", "sessionId": "session-dto", "sentAtUnixMs": 1767225600000_i64,
        "fingerprint": {"bodyHash": "a3d1", "lenBytes": 128, "blockSize": 4096,
            "blockHashes": ["a3d1"], "tokenEstimate": 32},
        "usage": {"inputTotal": 120, "inputNoCache": 20, "cacheRead": 100,
            "outputTotal": 3, "outputText": 3, "raw": {"cached_tokens": 100, "extra": null}},
        "ttftMs": 125, "lcpTokenUpper": 32,
        "responseCacheHeaders": {"x-cache-status": "hit"},
        "requestCacheHints": {"requestedWrite": false}
    }))
    .unwrap();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../contract-tests/dto");
    let plain = serde_json::to_value(result).unwrap();
    let mut structured = plain.clone();
    structured["output"] = Value::Null;
    let structured: GenerateTextResult = serde_json::from_value(structured).unwrap();
    for (file, value) in [
        ("GenerateTextResult/001.json", plain),
        (
            "GenerateTextResult/002.json",
            serde_json::to_value(structured).unwrap(),
        ),
        (
            "Recording/001.json",
            serde_json::to_value(recording).unwrap(),
        ),
        ("TraceRecord/001.json", serde_json::to_value(trace).unwrap()),
    ] {
        let path = root.join(file);
        if std::env::var_os("UPDATE_DTO_VECTORS").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, serde_json::to_string_pretty(&value).unwrap() + "\n").unwrap();
        }
        let expected: Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(value, expected, "{file}");
    }
}

#[test]
fn aimux_error_vectors_match_legacy_value_bytes() {
    use crate::dispatch::{Params, WireParams, decode};
    use aimux_provider::error::AiMuxError;

    let root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../contract-tests/dto/AiMuxError");
    let mut checked = 0;
    for entry in std::fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let json = std::fs::read(&path).unwrap();
        let value: Value = serde_json::from_slice(&json).unwrap();
        let expected = round_trip::<AiMuxError>(value).unwrap().to_string();
        let direct =
            decode::<AiMuxError>(Params::Wire(WireParams::new(&json, "params_json"))).unwrap();
        assert_eq!(
            crate::dispatch::serialize_result(direct).unwrap(),
            expected,
            "{}",
            path.display()
        );
        checked += 1;
    }
    assert!(checked > 0);
}
