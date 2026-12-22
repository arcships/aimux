//! Port of `provider-utils/src/evaluation-language-model.test.ts`, which
//! `@ai-sdk/provider-utils@5.0.55` renamed with its subject to
//! `src/decision-language-model.ts`. The renamed texts (provider suffix,
//! response-format name, error messages) are pinned to that file.
//!
//! Not ported: the WORKFLOW_SERIALIZE / WORKFLOW_DESERIALIZE hook case (a
//! TypeScript workflow runtime feature), the `specificationVersion`
//! constructor check (there is one language-model trait version here) and
//! the deprecated `doEvaluate` alias (aimux has `do_decide` only).

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::{Value, json};

use aimux_provider::AbortSignal;
use aimux_provider::decision_model::{
    DecisionAnswer, DecisionCallOptions, DecisionModel, DecisionModelV4StatePart, DecisionQuestion,
    DecisionQuestionType, DecisionResult,
};
use aimux_provider::error::{AiMuxError, ApiCallError};
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_message::{FilePart, LanguageModelMessage, TextPart, UserPart};
use aimux_provider::options::{CallOptions, ResponseFormat};
use aimux_provider::result::{GenerateContent, GenerateResult, StreamResult};
use aimux_provider::shared::{FileBytes, FileData, ResponseInfo};
use aimux_provider::types::{
    FinishReason, FinishReasonUnified, InputTokenUsage, OutputTokenUsage, Usage, Warning,
};
use aimux_provider_utils::{DecisionLanguageModel, DiagnosticScope};

struct MockLanguageModel {
    result: Mutex<Result<GenerateResult, AiMuxError>>,
    calls: Mutex<Vec<CallOptions>>,
    /// The call id of the diagnostic scope each call ran in.
    recordings: Mutex<Vec<Option<String>>>,
    /// Aborted from inside `do_generate`, as the TS test does.
    abort_during_call: Option<AbortSignal>,
}

#[async_trait]
impl LanguageModel for MockLanguageModel {
    fn provider(&self) -> &str {
        "test.language"
    }
    fn model_id(&self) -> &str {
        "test-model"
    }
    async fn do_generate(&self, options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        self.calls.lock().unwrap().push(options.clone());
        self.recordings
            .lock()
            .unwrap()
            .push(DiagnosticScope::current().map(|scope| scope.call_id().to_owned()));
        if let Some(signal) = &self.abort_during_call {
            signal.abort();
        }
        self.result.lock().unwrap().clone()
    }
    async fn do_stream(&self, _options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        unreachable!("decisions never stream")
    }
}

fn questions(value: Value) -> IndexMap<String, DecisionQuestion> {
    serde_json::from_value(value).unwrap()
}

fn base_questions() -> Value {
    json!({
        "category": {
            "type": "choice",
            "instructions": { "task": ["Pick the exact label"] },
            "criteria": {
                "Needs Review": { "meaning": "manual" },
                "Needs review": ["automatic"],
                "other": null
            }
        },
        "severity": {
            "type": "score",
            "instructions": ["Rate the impact"],
            "criteria": ["low", { "meaning": "medium" }, null]
        }
    })
}

fn options(questions_value: Value) -> DecisionCallOptions {
    DecisionCallOptions::new(
        vec![DecisionModelV4StatePart::json(
            json!({ "text": "test", "events": [1, null] }),
        )],
        questions(questions_value),
    )
}

fn generate_result(text: &str) -> GenerateResult {
    GenerateResult {
        structured_output_text: None,
        content: vec![GenerateContent::Text {
            text: text.to_string(),
            provider_metadata: None,
        }],
        finish_reason: FinishReason {
            unified: FinishReasonUnified::Stop,
            raw: Some("end".into()),
        },
        usage: Usage {
            input_tokens: InputTokenUsage {
                total: Some(20),
                no_cache: Some(15),
                cache_read: Some(5),
                cache_write: Some(0),
            },
            output_tokens: OutputTokenUsage {
                total: Some(12),
                text: Some(8),
                reasoning: Some(4),
            },
            raw: None,
        },
        warnings: vec![Warning::Other {
            message: "test warning".into(),
        }],
        provider_metadata: serde_json::from_value(json!({ "test": { "original": true } })).ok(),
        request: None,
        response: Some(ResponseInfo {
            id: Some("response".into()),
            timestamp: aimux_provider::Timestamp::from_unix_millis(0),
            model_id: Some("resolved".into()),
            headers: Some([("x-request-id".to_string(), "id".to_string())].into()),
            body: Some(json!({ "raw": true })),
        }),
    }
}

fn setup_with(
    result: Result<GenerateResult, AiMuxError>,
    abort_during_call: Option<AbortSignal>,
) -> (DecisionLanguageModel, Arc<MockLanguageModel>) {
    let language_model = Arc::new(MockLanguageModel {
        result: Mutex::new(result),
        calls: Mutex::default(),
        recordings: Mutex::default(),
        abort_during_call,
    });
    let model = DecisionLanguageModel::new(language_model.clone(), Some("test.decision".into()));
    (model, language_model)
}

fn setup(text: &str) -> (DecisionLanguageModel, Arc<MockLanguageModel>) {
    setup_with(Ok(generate_result(text)), None)
}

const DEFAULT_TEXT: &str = r#"{"q1":1.25,"q0":"c1"}"#;

fn user_json(call: &CallOptions) -> Value {
    let LanguageModelMessage::User { content, .. } = &call.prompt[1] else {
        panic!("expected a user message");
    };
    let UserPart::Text(part) = &content[0] else {
        panic!("expected text");
    };
    serde_json::from_str(&part.text).unwrap()
}

fn schema(call: &CallOptions) -> Value {
    match &call.response_format {
        Some(ResponseFormat::Json { schema, .. }) => schema.clone().unwrap(),
        other => panic!("expected json response format, got {other:?}"),
    }
}

fn mixed(extra: Value) -> DecisionCallOptions {
    let mut all = base_questions();
    all.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    options(all)
}

fn flag_boolean() -> Value {
    json!({ "flag": { "type": "boolean", "instructions": "Yes?" } })
}

/// TS: maps exact caller labels and fractional scores without inventing distributions
#[tokio::test]
async fn maps_exact_labels_and_fractional_scores() {
    let (model, mock) = setup(DEFAULT_TEXT);
    let result = model.do_decide(&options(base_questions())).await.unwrap();
    assert_eq!(
        result.answers["category"],
        DecisionAnswer::Choice {
            choice: "Needs review".into(),
            probabilities: None
        }
    );
    assert_eq!(
        result.answers["severity"],
        DecisionAnswer::Score {
            score: 1.25,
            probabilities: None
        }
    );
    assert_eq!(mock.calls.lock().unwrap().len(), 1);
}

// upstream: decision-language-model.test.ts › accepts exact choice labels when an internal option code is not returned
#[tokio::test]
async fn accepts_exact_choice_labels() {
    let (model, _) = setup(r#"{"q1":1.25,"q0":"Needs review"}"#);
    let result = model.do_decide(&options(base_questions())).await.unwrap();
    assert_eq!(
        result.answers["category"],
        DecisionAnswer::Choice {
            choice: "Needs review".into(),
            probabilities: None,
        }
    );
    assert_eq!(
        result.answers["severity"],
        DecisionAnswer::Score {
            score: 1.25,
            probabilities: None,
        }
    );
}

// upstream: decision-language-model.test.ts › prefers internal option codes over identical choice labels
#[tokio::test]
async fn prefers_internal_option_codes_over_identical_choice_labels() {
    let (model, _) = setup(r#"{"q0":"c1"}"#);
    let opts = DecisionCallOptions {
        questions: questions(json!({
            "category": {
                "type": "choice",
                "criteria": { "c1": "first label", "other": "second label" }
            }
        })),
        ..options(json!({}))
    };
    let result = model.do_decide(&opts).await.unwrap();
    assert_eq!(
        result.answers["category"],
        DecisionAnswer::Choice {
            choice: "other".into(),
            probabilities: None,
        }
    );
}

// upstream: decision-language-model.test.ts › forwards maxOutputTokens to the language model
#[tokio::test]
async fn forwards_max_output_tokens() {
    for max_output_tokens in [None, Some(1), Some(512)] {
        let (model, mock) = setup(DEFAULT_TEXT);
        let opts = DecisionCallOptions {
            max_output_tokens,
            ..options(base_questions())
        };
        model.do_decide(&opts).await.unwrap();
        let calls = mock.calls.lock().unwrap();
        assert_eq!(calls[0].max_output_tokens, max_output_tokens);
    }
}

// upstream: decision-language-model.test.ts › forwards reasoning and defaults to none when omitted
#[tokio::test]
async fn forwards_reasoning_and_defaults_to_none_when_omitted() {
    for reasoning in [
        None,
        Some(aimux_provider::types::ReasoningEffort::ProviderDefault),
        Some(aimux_provider::types::ReasoningEffort::None),
        Some(aimux_provider::types::ReasoningEffort::Minimal),
        Some(aimux_provider::types::ReasoningEffort::Max),
    ] {
        let (model, mock) = setup(DEFAULT_TEXT);
        let opts = DecisionCallOptions {
            reasoning,
            max_output_tokens: Some(512),
            ..options(base_questions())
        };
        model.do_decide(&opts).await.unwrap();
        let calls = mock.calls.lock().unwrap();
        assert_eq!(
            calls[0].reasoning,
            Some(reasoning.unwrap_or(aimux_provider::types::ReasoningEffort::None))
        );
        assert_eq!(calls[0].max_output_tokens, Some(512));
    }
}

/// TS: uses a portable flat schema with required fields and internal option codes
#[tokio::test]
async fn uses_flat_schema_with_internal_option_codes() {
    let (model, mock) = setup(DEFAULT_TEXT);
    let opts = options(base_questions());
    model.do_decide(&opts).await.unwrap();
    let calls = mock.calls.lock().unwrap();
    let call = &calls[0];
    let Some(ResponseFormat::Json { name, .. }) = &call.response_format else {
        panic!("expected json");
    };
    // @ai-sdk/provider-utils@5.0.88 src/decision-language-model.test.ts:121
    assert_eq!(name.as_deref(), Some("decision"));
    let schema = schema(call);
    assert_eq!(schema["type"], "object");
    assert_eq!(
        schema["properties"]["q0"],
        json!({ "type": "string", "enum": ["c0", "c1", "c2"] })
    );
    assert_eq!(schema["properties"]["q1"]["type"], "number");
    assert!(
        schema["properties"]["q1"]["description"]
            .as_str()
            .unwrap()
            .contains("0 to 2")
    );
    assert_eq!(schema["required"], json!(["q0", "q1"]));
    assert_eq!(schema["additionalProperties"], false);
    let base = base_questions();
    assert_eq!(
        user_json(call),
        json!({
            "questions": {
                "q0": {
                    "id": "category",
                    "type": "choice",
                    "instructions": base["category"]["instructions"],
                    "criteria": {
                        "c0": { "label": "Needs Review", "description": { "meaning": "manual" } },
                        "c1": { "label": "Needs review", "description": ["automatic"] },
                        "c2": { "label": "other", "description": null }
                    }
                },
                "q1": {
                    "id": "severity",
                    "type": "score",
                    "instructions": base["severity"]["instructions"],
                    "criteria": base["severity"]["criteria"]
                }
            }
        })
    );
    let LanguageModelMessage::User { content, .. } = &call.prompt[1] else {
        panic!("expected user message");
    };
    assert_eq!(
        content[1],
        UserPart::Text(TextPart {
            text: "Shared state:".to_string(),
            provider_options: None,
        })
    );
    assert_eq!(
        content[2],
        UserPart::Text(TextPart {
            text: json!({ "text": "test", "events": [1, null] }).to_string(),
            provider_options: None,
        })
    );
    assert!(call.temperature.is_none() && call.tools.is_none());
    assert_eq!(
        call.reasoning,
        Some(aimux_provider::types::ReasoningEffort::None)
    );
}

/// TS: preserves usage, response, warnings, and provider metadata
#[tokio::test]
async fn preserves_usage_response_warnings_and_metadata() {
    let (model, _) = setup(DEFAULT_TEXT);
    let output = model.do_decide(&options(base_questions())).await.unwrap();
    let expected = generate_result(DEFAULT_TEXT);
    let usage = output.usage.unwrap();
    assert_eq!(
        (usage.input_tokens, usage.output_tokens),
        (Some(20), Some(12))
    );
    assert_eq!(output.warnings.len(), 1);
    assert_eq!(
        serde_json::to_value(&output.response).unwrap(),
        serde_json::to_value(&expected.response).unwrap()
    );
    assert_eq!(output.provider_metadata, expected.provider_metadata);
}

/// TS: forwards cancellation, headers, and provider options unchanged
#[tokio::test]
async fn forwards_cancellation_headers_and_provider_options() {
    let (model, mock) = setup(DEFAULT_TEXT);
    let signal = AbortSignal::new();
    let mut opts = options(base_questions());
    opts.abort_signal = Some(signal.clone());
    opts.headers = Some([("test".to_string(), "header".to_string())].into());
    opts.provider_options = serde_json::from_value(json!({ "test": { "reasoning": "low" } })).ok();
    model.do_decide(&opts).await.unwrap();
    let calls = mock.calls.lock().unwrap();
    assert!(calls[0].abort_signal.is_some());
    assert_eq!(calls[0].headers, opts.headers);
    assert_eq!(calls[0].provider_options, opts.provider_options);
    assert_eq!(
        calls[0].reasoning,
        Some(aimux_provider::types::ReasoningEffort::None)
    );
}

/// TS: preserves Boolean P(true) %s without thresholding in a mixed decision
#[tokio::test]
async fn preserves_boolean_probability_in_mixed_decision() {
    for probability in [0.0, 0.02, 0.5, 0.98, 1.0] {
        let text = json!({ "q2": probability, "q1": 1.25, "q0": "c1" }).to_string();
        let (model, mock) = setup(&text);
        let flag = json!({
            "type": "boolean",
            "instructions": { "task": ["Is a refund requested?"] },
            "criteria": {
                "true": { "meaning": "A refund is requested" },
                "false": ["No refund requested"]
            }
        });
        let result: DecisionResult = model
            .do_decide(&mixed(json!({ "flag": flag })))
            .await
            .unwrap();
        assert_eq!(
            model.supported_question_types(),
            [
                DecisionQuestionType::Choice,
                DecisionQuestionType::Score,
                DecisionQuestionType::Boolean
            ]
        );
        assert_eq!(
            result.answers["flag"],
            DecisionAnswer::Boolean { probability }
        );
        assert_eq!(
            result.answers.keys().collect::<Vec<_>>(),
            ["category", "severity", "flag"]
        );
        let calls = mock.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let schema = schema(&calls[0]);
        let q2 = &schema["properties"]["q2"];
        assert_eq!(q2["type"], "number");
        assert!(q2["description"].as_str().unwrap().contains("probability"));
        assert!(q2.get("minimum").is_none() && q2.get("maximum").is_none());
        assert_eq!(schema["required"], json!(["q0", "q1", "q2"]));
        let mut expected = json!({ "id": "flag" });
        expected
            .as_object_mut()
            .unwrap()
            .extend(flag.as_object().unwrap().clone());
        assert_eq!(user_json(&calls[0])["questions"]["q2"], expected);
        let LanguageModelMessage::System { content, .. } = &calls[0].prompt[0] else {
            panic!("expected system");
        };
        assert!(content.contains("not confidence in whichever outcome"));
    }
}

/// TS: supports Boolean questions without criteria
#[tokio::test]
async fn supports_boolean_without_criteria() {
    let (model, _) = setup(r#"{"q0":0.25}"#);
    let opts = DecisionCallOptions {
        state: vec![DecisionModelV4StatePart::text("test")],
        questions: questions(flag_boolean()),
        ..options(json!({}))
    };
    let result = model.do_decide(&opts).await.unwrap();
    assert_eq!(
        result.answers["flag"],
        DecisionAnswer::Boolean { probability: 0.25 }
    );
}

fn assert_invalid_response(error: &AiMuxError) {
    assert!(
        matches!(error, AiMuxError::InvalidResponseData { .. }),
        "got {error:?}"
    );
}

/// TS: rejects invalid Boolean probability %s without returning partial answers
#[tokio::test]
async fn rejects_invalid_boolean_probability() {
    for value in [
        "-0.01", "1.01", "1e999", "-1e999", "null", "true", "false", "\"0.5\"", "{}", "[]",
    ] {
        let (model, _) = setup(&format!(r#"{{"q0":"c1","q1":1.25,"q2":{value}}}"#));
        let error = model.do_decide(&mixed(flag_boolean())).await.unwrap_err();
        assert_invalid_response(&error);
    }
}

/// TS: rejects missing or extra answers for mixed Boolean decisions: %s
#[tokio::test]
async fn rejects_missing_or_extra_answers_for_mixed_boolean() {
    for text in [
        r#"{"q0":"c1","q1":1.25}"#,
        r#"{"q0":"c1","q1":1.25,"q2":0.5,"extra":0.5}"#,
    ] {
        let (model, _) = setup(text);
        let error = model.do_decide(&mixed(flag_boolean())).await.unwrap_err();
        assert_invalid_response(&error);
    }
}

/// TS: rejects %s even with valid JSON
#[tokio::test]
async fn rejects_unfinished_generations_even_with_valid_json() {
    for unified in [
        FinishReasonUnified::Length,
        FinishReasonUnified::ContentFilter,
        FinishReasonUnified::ToolCalls,
        FinishReasonUnified::Error,
        FinishReasonUnified::Other,
    ] {
        let mut result = generate_result(DEFAULT_TEXT);
        result.finish_reason = FinishReason {
            unified,
            raw: Some("raw".into()),
        };
        let (model, _) = setup_with(Ok(result), None);
        let error = model
            .do_decide(&options(base_questions()))
            .await
            .unwrap_err();
        assert_invalid_response(&error);
    }
}

/// TS: rejects malformed decision output %s
#[tokio::test]
async fn rejects_malformed_decision_output() {
    for text in [
        "",
        "not JSON",
        "```json\n{}\n```",
        "null",
        "[]",
        "{}",
        r#"{"q0":"c1"}"#,
        r#"{"q0":"c1","q1":1,"extra":true}"#,
        r#"{"q0":"C1","q1":1}"#,
        r#"{"q0":"c01","q1":1}"#,
        r#"{"q0":"c3","q1":1}"#,
        r#"{"q0":1,"q1":1}"#,
        r#"{"q0":"c1","q1":"1"}"#,
        r#"{"q0":"c1","q1":-0.01}"#,
        r#"{"q0":"c1","q1":2.01}"#,
        r#"{"q0":"c1","q1":1e999}"#,
        r#"{"q0":"c1","q1":null}"#,
        r#"{"q0":"c1","q1":1,"__proto__":{}}"#,
    ] {
        let (model, _) = setup(text);
        let error = model
            .do_decide(&options(base_questions()))
            .await
            .unwrap_err();
        assert_invalid_response(&error);
    }
}

/// TS: joins text parts and ignores reasoning
#[tokio::test]
async fn joins_text_parts_and_ignores_reasoning() {
    let mut result = generate_result("");
    let text = |t: &str| GenerateContent::Text {
        text: t.to_string(),
        provider_metadata: None,
    };
    result.content = vec![
        GenerateContent::Reasoning(aimux_provider::result::ReasoningOutput {
            text: "internal".into(),
            provider_metadata: None,
        }),
        text(r#"{"q0":"c1","#),
        text(r#""q1":1}"#),
    ];
    let (model, _) = setup_with(Ok(result), None);
    let output = model.do_decide(&options(base_questions())).await.unwrap();
    assert_eq!(
        output.answers["severity"],
        DecisionAnswer::Score {
            score: 1.0,
            probabilities: None
        }
    );
}

/// TS: preserves unusual IDs without using them as schema property names
#[tokio::test]
async fn preserves_unusual_ids() {
    let (model, _) = setup(DEFAULT_TEXT);
    let base = base_questions();
    let weird = json!({ "__proto__": base["category"], "a.b [✓]": base["severity"] });
    let output = model.do_decide(&options(weird)).await.unwrap();
    assert_eq!(
        output.answers.keys().collect::<Vec<_>>(),
        ["__proto__", "a.b [✓]"]
    );
}

/// TS: does not retry or wrap language-model errors
#[tokio::test]
async fn does_not_retry_or_wrap_language_model_errors() {
    let error = AiMuxError::ApiCall(Box::new(ApiCallError {
        status_code: Some(429),
        is_retryable: true,
        ..ApiCallError::new("retry later", "https://example.com", json!({}))
    }));
    let (model, mock) = setup_with(Err(error), None);
    let got = model
        .do_decide(&options(base_questions()))
        .await
        .unwrap_err();
    assert!(matches!(&got, AiMuxError::ApiCall(d) if d.message == "retry later"));
    assert_eq!(mock.calls.lock().unwrap().len(), 1);
}

/// TS: rejects pre-aborted requests without invoking the model
#[tokio::test]
async fn rejects_pre_aborted_requests() {
    let (model, mock) = setup(DEFAULT_TEXT);
    let signal = AbortSignal::new();
    signal.abort();
    let mut opts = options(base_questions());
    opts.abort_signal = Some(signal);
    let error = model.do_decide(&opts).await.unwrap_err();
    assert!(matches!(error, AiMuxError::Aborted(_)));
    assert!(mock.calls.lock().unwrap().is_empty());
}

/// TS: checks cancellation after the model returns
#[tokio::test]
async fn checks_cancellation_after_the_model_returns() {
    let signal = AbortSignal::new();
    let (model, _) = setup_with(Ok(generate_result(DEFAULT_TEXT)), Some(signal.clone()));
    let mut opts = options(base_questions());
    opts.abort_signal = Some(signal);
    let error = model.do_decide(&opts).await.unwrap_err();
    assert!(matches!(error, AiMuxError::Aborted(_)));
}

/// TS: rejects invalid rubric shapes before model I/O
#[tokio::test]
async fn rejects_invalid_rubric_shapes_before_model_io() {
    let base = base_questions();
    for invalid in [
        json!({}),
        json!({ "category": { "type": "choice", "instructions": base["category"]["instructions"], "criteria": {} } }),
        json!({ "severity": { "type": "score", "instructions": base["severity"]["instructions"], "criteria": [] } }),
    ] {
        let (model, mock) = setup(DEFAULT_TEXT);
        let opts = DecisionCallOptions {
            state: vec![DecisionModelV4StatePart::text("text")],
            questions: questions(invalid),
            ..options(json!({}))
        };
        let error = model.do_decide(&opts).await.unwrap_err();
        assert!(
            matches!(error, AiMuxError::InvalidArgument { .. }),
            "got {error:?}"
        );
        assert!(mock.calls.lock().unwrap().is_empty());
    }
}

/// `@ai-sdk/provider-utils@5.0.55 src/decision-language-model.ts:22-37`:
/// the provider defaults to the language model's with a `.decision` suffix.
#[test]
fn provider_defaults_to_the_language_provider_with_a_decision_suffix() {
    let language_model = Arc::new(MockLanguageModel {
        result: Mutex::new(Ok(generate_result(DEFAULT_TEXT))),
        calls: Mutex::default(),
        recordings: Mutex::default(),
        abort_during_call: None,
    });
    let model = DecisionLanguageModel::new(language_model.clone(), None);
    assert_eq!(model.provider(), "test.language.decision");
    assert_eq!(model.model_id(), "test-model");
    assert_eq!(model.specification_version(), "v4");
    let named = DecisionLanguageModel::new(language_model, Some("custom".into()));
    assert_eq!(named.provider(), "custom");
}

fn error_message(error: AiMuxError) -> String {
    match error {
        AiMuxError::InvalidArgument { message, .. }
        | AiMuxError::InvalidResponseData { message, .. } => message,
        other => panic!("unexpected error {other:?}"),
    }
}

/// `decision-language-model.ts:79-96,170-200,204-250`: the error texts.
#[tokio::test]
async fn errors_use_the_upstream_decision_messages() {
    let mut unfinished = generate_result(DEFAULT_TEXT);
    unfinished.finish_reason.unified = FinishReasonUnified::Length;
    let (model, _) = setup_with(Ok(unfinished), None);
    assert_eq!(
        error_message(
            model
                .do_decide(&options(base_questions()))
                .await
                .unwrap_err()
        ),
        "Decision did not complete: length."
    );
    for (text, expected) in [
        ("not JSON", "Decision did not return valid JSON."),
        ("{}", "Decision must return exactly one value per question."),
        (
            r#"{"q0":"c9","q1":1}"#,
            "Question \"category\" selected an unknown option.",
        ),
        (
            r#"{"q0":"c1","q1":2.5}"#,
            "Question \"severity\" returned a score outside its rubric.",
        ),
    ] {
        let (model, _) = setup(text);
        assert_eq!(
            error_message(
                model
                    .do_decide(&options(base_questions()))
                    .await
                    .unwrap_err()
            ),
            expected
        );
    }
    let (model, _) = setup(r#"{"q0":"c1","q1":1,"q2":2}"#);
    assert_eq!(
        error_message(model.do_decide(&mixed(flag_boolean())).await.unwrap_err()),
        "Question \"flag\" must return P(true) as a finite probability in [0, 1]."
    );
    let (model, _) = setup(DEFAULT_TEXT);
    assert_eq!(
        error_message(model.do_decide(&options(json!({}))).await.unwrap_err()),
        "Invalid argument for parameter questions: Decision requires at least one question."
    );
}

/// The language-model exchange belongs to the decision's diagnostic scope: the
/// call runs in the `DiagnosticScope` `decide` sets.
#[tokio::test]
async fn the_language_model_call_joins_the_decision_recording() {
    let (model, mock) = setup(DEFAULT_TEXT);
    let scope = DiagnosticScope::without_observers("call-decision");
    DiagnosticScope::scope(Some(scope), model.do_decide(&options(base_questions())))
        .await
        .unwrap();
    assert_eq!(
        *mock.recordings.lock().unwrap(),
        [Some("call-decision".to_owned())]
    );
}

// upstream: @ai-sdk/provider-utils@5.0.88 decision-language-model.test.ts:401-428
#[tokio::test]
async fn sends_images_as_files_and_preserves_state_part_order_in_the_prompt() {
    let (model, mock) = setup(DEFAULT_TEXT);
    let image = FilePart {
        media_type: "image/png".into(),
        data: FileData::Data {
            data: FileBytes::Binary(vec![1, 2]),
        },
        filename: None,
        provider_options: serde_json::from_value(json!({ "test": { "detail": "high" } })).ok(),
    };
    let opts = DecisionCallOptions::new(
        vec![
            DecisionModelV4StatePart::text("Inspect."),
            DecisionModelV4StatePart::File(image.clone()),
            DecisionModelV4StatePart::json(json!([1, null])),
        ],
        questions(base_questions()),
    );
    model.do_decide(&opts).await.unwrap();
    let calls = mock.calls.lock().unwrap();
    let LanguageModelMessage::User { content, .. } = &calls[0].prompt[1] else {
        panic!("expected user message");
    };
    assert_eq!(content.len(), 5);
    assert!(matches!(&content[0], UserPart::Text(part) if part.text.contains("\"questions\"")));
    assert_eq!(
        content[1],
        UserPart::Text(TextPart {
            text: "Shared state:".into(),
            provider_options: None,
        })
    );
    assert_eq!(
        content[2],
        UserPart::Text(TextPart {
            text: "Inspect.".into(),
            provider_options: None,
        })
    );
    assert_eq!(content[3], UserPart::File(image));
    assert_eq!(
        content[4],
        UserPart::Text(TextPart {
            text: "[1,null]".into(),
            provider_options: None,
        })
    );
}

// upstream: @ai-sdk/provider-utils@5.0.88 decision-language-model.test.ts:430-444
#[tokio::test]
async fn rejects_unsupported_media_before_generating_a_decision() {
    let (model, mock) = setup(DEFAULT_TEXT);
    let opts = DecisionCallOptions::new(
        vec![DecisionModelV4StatePart::File(FilePart {
            media_type: "audio/wav".into(),
            data: FileData::Data {
                data: FileBytes::Base64("AAAA".into()),
            },
            filename: None,
            provider_options: None,
        })],
        questions(base_questions()),
    );
    let error = model.do_decide(&opts).await.unwrap_err();
    assert!(
        matches!(&error, AiMuxError::UnsupportedFunctionality(msg)
            if msg == "'Decision file media type: audio/wav' functionality not supported."),
        "got {error:?}"
    );
    assert!(mock.calls.lock().unwrap().is_empty());
}

// upstream: @ai-sdk/provider-utils@5.0.88 decision-language-model.test.ts:446-504
#[tokio::test]
async fn includes_criteria_only_questions_in_the_model_prompt() {
    let (model, mock) = setup(r#"{"q0":"c0","q1":0.75,"q2":0.8}"#);
    let criteria_only = json!({
        "category": {
            "type": "choice",
            "criteria": { "billing": ["Charges"], "other": null }
        },
        "severity": {
            "type": "score",
            "criteria": ["Low", "High"]
        },
        "refund": {
            "type": "boolean",
            "criteria": { "true": { "intent": "Refund" } }
        }
    });
    let result = model.do_decide(&options(criteria_only)).await.unwrap();
    assert_eq!(
        result.answers["category"],
        DecisionAnswer::Choice {
            choice: "billing".into(),
            probabilities: None,
        }
    );
    assert_eq!(
        result.answers["severity"],
        DecisionAnswer::Score {
            score: 0.75,
            probabilities: None,
        }
    );
    assert_eq!(
        result.answers["refund"],
        DecisionAnswer::Boolean { probability: 0.8 }
    );
    let calls = mock.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        user_json(&calls[0]),
        json!({
            "questions": {
                "q0": {
                    "id": "category",
                    "type": "choice",
                    "criteria": {
                        "c0": { "label": "billing", "description": ["Charges"] },
                        "c1": { "label": "other", "description": null }
                    }
                },
                "q1": {
                    "id": "severity",
                    "type": "score",
                    "criteria": ["Low", "High"]
                },
                "q2": {
                    "id": "refund",
                    "type": "boolean",
                    "criteria": { "true": { "intent": "Refund" } }
                }
            }
        })
    );
}
