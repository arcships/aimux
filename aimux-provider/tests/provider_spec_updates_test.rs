//! Contract tests for the V4 provider types that follow
//! `@ai-sdk/provider@4.0.40` (`packages/provider/src/...`).

use aimux_provider::decision_model::{
    DecisionAnswer, DecisionCallOptions, DecisionQuestion, DecisionQuestionType, DecisionQuestions,
    validate_decision_answers, validate_decision_input,
};
use aimux_provider::embedding_model::EmbeddingCallOptions;
use aimux_provider::result::GenerateResult;
use aimux_provider::stream_part::StreamPart;
use aimux_provider::transcription_model::{
    TranscriptionCallOptions, TranscriptionResult, TranscriptionTimestampGranularity,
};
use aimux_provider::types::{FinishReasonUnified, ReasoningEffort};
use aimux_provider::video_model::VideoData;
use indexmap::IndexMap;
use serde_json::json;

/// `language-model-v4-finish-reason.ts` (`10026d15b3`): `interrupted` is a
/// unified finish reason, transmitted as `interrupted`.
#[test]
fn interrupted_finish_reason_round_trips() {
    assert_eq!(FinishReasonUnified::Interrupted.to_string(), "interrupted");
    assert_eq!(
        "interrupted".parse::<FinishReasonUnified>(),
        Ok(FinishReasonUnified::Interrupted)
    );
    assert_eq!(
        serde_json::to_value(FinishReasonUnified::Interrupted).unwrap(),
        json!("interrupted")
    );
    assert_eq!(
        serde_json::from_value::<FinishReasonUnified>(json!("interrupted")).unwrap(),
        FinishReasonUnified::Interrupted
    );
}

/// `language-model-v4-call-options.ts` (`268225c965`): `max` is a reasoning
/// level.
#[test]
fn max_reasoning_effort_round_trips() {
    assert_eq!(ReasoningEffort::Max.to_string(), "max");
    assert_eq!("max".parse::<ReasoningEffort>(), Ok(ReasoningEffort::Max));
    assert_eq!(
        serde_json::to_value(ReasoningEffort::Max).unwrap(),
        json!("max")
    );
    assert_eq!(
        serde_json::from_value::<ReasoningEffort>(json!("max")).unwrap(),
        ReasoningEffort::Max
    );
}

/// `language-model-v4-stream-part.ts` (`9754014925`): a unit `ping` part,
/// carried unchanged when the stream is re-typed.
#[test]
fn ping_stream_part_round_trips_and_survives_payload_mapping() {
    let value = serde_json::to_value(StreamPart::<(), (), ()>::Ping).unwrap();
    assert_eq!(value, json!({ "type": "ping" }));
    let part: StreamPart<(), (), ()> = serde_json::from_value(value).unwrap();
    assert!(matches!(part.map_tool_call(|_| 1), StreamPart::Ping));
}

/// `video-model-v4-result.ts:14`: `uploaded` carries only the media type.
#[test]
fn uploaded_video_data_round_trips() {
    assert_eq!(
        serde_json::to_value(VideoData::Uploaded {
            media_type: "video/mp4".into()
        })
        .unwrap(),
        json!({ "type": "uploaded", "mediaType": "video/mp4" })
    );
}

/// `embedding-model-v4-call-options.ts` (`4dbc9023cd`): `dimensions` is a
/// call option, not an unknown provider option.
#[test]
fn embedding_call_options_accept_dimensions() {
    let options: EmbeddingCallOptions =
        serde_json::from_value(json!({ "values": ["a"], "dimensions": 256 })).unwrap();
    assert_eq!(options.dimensions, Some(256));
}

/// `transcription-model-v4-call-options.ts:34` and
/// `transcription-model-v4-result.ts:38`: timing granularities are requested
/// and word timings are returned.
#[test]
fn transcription_accepts_timestamp_granularities_and_returns_words() {
    let options: TranscriptionCallOptions = serde_json::from_value(json!({
        "audio": "AAEC",
        "mediaType": "audio/mpeg",
        "timestampGranularities": ["word", "segment"]
    }))
    .unwrap();
    assert_eq!(
        options.timestamp_granularities,
        Some(vec![
            TranscriptionTimestampGranularity::Word,
            TranscriptionTimestampGranularity::Segment
        ])
    );

    let result: TranscriptionResult = serde_json::from_value(json!({
        "text": "hello world",
        "segments": [],
        "words": [
            { "text": "hello", "startSecond": 0.0, "endSecond": 0.4 },
            { "text": "world", "startSecond": 0.4, "endSecond": 0.8 }
        ],
        "warnings": [],
        "response": {}
    }))
    .unwrap();
    let words = result.words.unwrap();
    assert_eq!(words.len(), 2);
    assert_eq!(words[1].text, "world");
    assert_eq!(words[1].start_second, 0.4);
}

/// `language-model-v4-generate-result.ts` (`547534798c`): structured output
/// can select text that differs from the concatenated content.
#[test]
fn generate_result_accepts_structured_output_text() {
    let result: GenerateResult = serde_json::from_value(json!({
        "content": [{ "type": "text", "text": "draft {\"a\":1} final {\"a\":2}" }],
        "structuredOutputText": "{\"a\":2}",
        "finishReason": { "unified": "stop" },
        "usage": { "inputTokens": {}, "outputTokens": {} },
        "warnings": []
    }))
    .unwrap();
    assert_eq!(result.structured_output_text.as_deref(), Some("{\"a\":2}"));
}

/// `decision-model-v4-question.ts` (`60cc252798`): instructions are optional
/// and a single Score level is valid.
#[test]
fn decision_score_accepts_one_level_and_optional_instructions() {
    let questions: DecisionQuestions = serde_json::from_value(json!({
        "severity": { "type": "score", "criteria": ["only"] }
    }))
    .unwrap();
    let question = &questions["severity"];
    assert_eq!(question.instructions(), None);
    assert_eq!(question.question_type(), DecisionQuestionType::Score);
    validate_decision_input(&questions).unwrap();
}

/// `decision-model-v4-result.ts`: a refusal is valid for any question type.
#[test]
fn decision_answers_accept_refusal() {
    let questions: DecisionQuestions = serde_json::from_value(json!({
        "category": {
            "type": "choice",
            "criteria": { "a": "A", "b": "B" }
        }
    }))
    .unwrap();
    let answers: IndexMap<String, DecisionAnswer> =
        serde_json::from_value(json!({ "category": { "type": "refusal" } })).unwrap();
    assert_eq!(answers["category"], DecisionAnswer::Refusal);
    validate_decision_answers(&questions, &answers, None).unwrap();
}

/// `0957554539`: `box` questions and answers carry normalized edges.
#[test]
fn decision_box_question_and_answer_round_trip() {
    let questions: DecisionQuestions = serde_json::from_value(json!({
        "target": { "type": "box", "instructions": "The cat" }
    }))
    .unwrap();
    let DecisionQuestion::Box { .. } = &questions["target"] else {
        panic!("expected a box question");
    };
    let answers: IndexMap<String, DecisionAnswer> = serde_json::from_value(json!({
        "target": {
            "type": "box",
            "box": { "top": 0.1, "bottom": 0.9, "left": 0.2, "right": 0.8 }
        }
    }))
    .unwrap();
    validate_decision_answers(&questions, &answers, None).unwrap();

    let invalid: IndexMap<String, DecisionAnswer> = serde_json::from_value(json!({
        "target": {
            "type": "box",
            "box": { "top": 0.9, "bottom": 0.1, "left": 0.2, "right": 0.8 }
        }
    }))
    .unwrap();
    assert!(validate_decision_answers(&questions, &invalid, None).is_err());
}

/// `decision-model-v4-call-options.ts` (`0c2a9de5de`) and
/// `decision-model-v4-state.ts` (`9184a35d40`): `state` is multimodal parts and
/// `maxOutputTokens`/`reasoning` are call options.
#[test]
fn decision_call_options_accept_multimodal_state_max_output_tokens_and_reasoning() {
    let options: DecisionCallOptions = serde_json::from_value(json!({
        "state": [
            { "type": "text", "text": "state" },
            { "type": "json", "value": { "ticket": 1 } },
            {
                "type": "file",
                "mediaType": "image/png",
                "data": { "type": "data", "data": "iVBORw==" }
            }
        ],
        "questions": {
            "flag": { "type": "boolean", "instructions": "Yes?" }
        },
        "maxOutputTokens": 512,
        "reasoning": "max"
    }))
    .unwrap();
    assert_eq!(options.state.len(), 3);
    assert_eq!(options.max_output_tokens, Some(512));
    assert_eq!(options.reasoning, Some(ReasoningEffort::Max));
    assert_eq!(options.questions.len(), 1);
}
