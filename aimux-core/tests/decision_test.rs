//! `decide` and the `DecisionModelV4` shapes, pinned to
//! `ai@7.1.1 src/decide/{decide,decision-state,validate-decision}.ts` and
//! `@ai-sdk/provider@4.0.40 src/decision-model/v4`.
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use aimux_core::decide::{DecideOptions, DecideUsage, decide};
use aimux_provider::content::FilePartData;
use aimux_provider::decision_model::*;
use aimux_provider::download::{DownloadFunction, DownloadedFile, PlannedDownload};
use aimux_provider::error::ApiCallError;
use aimux_provider::language_model_message::{FilePart, TextPart};
use aimux_provider::shared::{FileBytes, FileData, ResponseInfo};
use aimux_provider::{AbortSignal, AiMuxError};
use async_trait::async_trait;
use indexmap::IndexMap;
use serde_json::json;

/// The answer of each call, by zero-based call index.
type Answers = Box<dyn FnMut(usize) -> Result<DecisionResult, AiMuxError> + Send>;

/// A model that answers with what the test gives it.
struct TestModel {
    calls: AtomicUsize,
    pending: bool,
    supported: &'static [DecisionQuestionType],
    answers: Mutex<Answers>,
    seen: Mutex<Vec<DecisionCallOptions>>,
}

impl TestModel {
    fn new(
        answers: impl FnMut(usize) -> Result<DecisionResult, AiMuxError> + Send + 'static,
    ) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            pending: false,
            supported: DecisionQuestionType::ALL,
            answers: Mutex::new(Box::new(answers)),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn pending() -> Self {
        Self {
            pending: true,
            ..Self::new(|_| Ok(valid()))
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

#[async_trait]
impl DecisionModel for TestModel {
    fn provider(&self) -> &str {
        "test-provider"
    }
    fn model_id(&self) -> &str {
        "test-model"
    }
    fn supported_question_types(&self) -> &[DecisionQuestionType] {
        self.supported
    }
    async fn do_decide(&self, options: &DecisionCallOptions) -> Result<DecisionResult, AiMuxError> {
        let call = self.calls.fetch_add(1, Ordering::Relaxed);
        self.seen.lock().unwrap().push(options.clone());
        if self.pending {
            std::future::pending::<()>().await;
        }
        (self.answers.lock().unwrap())(call)
    }
}

fn questions() -> DecisionQuestions {
    serde_json::from_value(json!({
        "choice": {"type": "choice", "instructions": "choose", "criteria": {"yes": null, "no": "Not now"}},
        "score": {"type": "score", "instructions": "score", "criteria": ["low", "high"]},
        "boolean": {"type": "boolean", "instructions": "true?"}
    }))
    .unwrap()
}

fn options() -> DecideOptions {
    DecideOptions::new("text", questions())
}

fn answers(value: serde_json::Value) -> IndexMap<String, DecisionAnswer> {
    serde_json::from_value(value).unwrap()
}

fn result(answers: IndexMap<String, DecisionAnswer>) -> DecisionResult {
    DecisionResult {
        answers,
        rounding: None,
        usage: None,
        warnings: Vec::new(),
        provider_metadata: None,
        response: None,
    }
}

fn valid() -> DecisionResult {
    result(answers(json!({
        "choice": {"type": "choice", "choice": "yes"},
        "score": {"type": "score", "score": 0.6},
        "boolean": {"type": "boolean", "probability": 0.25}
    })))
}

fn retryable() -> AiMuxError {
    let mut error = ApiCallError::new("busy", "https://example.test/decide", json!({}));
    error.status_code = Some(503);
    error.is_retryable = true;
    AiMuxError::ApiCall(Box::new(error))
}

fn message(error: AiMuxError) -> String {
    match error {
        AiMuxError::InvalidArgument { message, .. }
        | AiMuxError::InvalidResponseData { message, .. }
        | AiMuxError::UnsupportedFunctionality(message) => message,
        other => panic!("unexpected error {other:?}"),
    }
}

/// `question.ts`: Choice criteria are an option map, Score criteria an
/// ordered list, Boolean criteria optional `true`/`false` descriptions; a
/// description is a string, object, array or null.
#[test]
fn questions_have_the_v4_shape() {
    let questions = questions();
    assert_eq!(
        questions.keys().collect::<Vec<_>>(),
        ["choice", "score", "boolean"]
    );
    let DecisionQuestion::Choice { criteria, .. } = &questions["choice"] else {
        panic!("expected choice");
    };
    assert_eq!(criteria["yes"], None);
    assert_eq!(criteria["no"], Some(DecisionInput::Text("Not now".into())));
    assert_eq!(
        questions["boolean"].question_type(),
        DecisionQuestionType::Boolean
    );
    let structured: DecisionQuestion = serde_json::from_value(json!({
        "type": "boolean",
        "instructions": {"question": "urgent?"},
        "criteria": {"true": ["blocked"], "false": null}
    }))
    .unwrap();
    assert_eq!(
        serde_json::to_value(&structured).unwrap(),
        json!({"type": "boolean", "instructions": {"question": "urgent?"}, "criteria": {"true": ["blocked"], "false": null}})
    );
    for description in [json!(true), json!(42)] {
        assert!(
            serde_json::from_value::<DecisionQuestion>(
                json!({"type": "choice", "instructions": "x", "criteria": {"a": description}})
            )
            .is_err()
        );
    }
    assert!(
        serde_json::from_value::<DecisionQuestion>(
            json!({"type": "choice", "instructions": 7, "criteria": {"a": null}})
        )
        .is_err()
    );
}

/// `decision-model-v4.ts:6-16`: the specification version is "v4".
#[test]
fn models_report_specification_version_v4() {
    assert_eq!(
        TestModel::new(|_| Ok(valid())).specification_version(),
        "v4"
    );
}

/// `validate-decision.ts:61-93`, run before any model call
/// (`decide.ts:77`).
#[tokio::test]
async fn invalid_input_is_rejected_before_the_model_is_called() {
    let model = TestModel::new(|_| Ok(valid()));
    let cases = [
        (
            json!({}),
            "Invalid argument for parameter questions: must be a nonempty question map",
        ),
        (
            json!({"team": {"type": "choice", "instructions": "x", "criteria": {}}}),
            "Invalid argument for parameter questions.team: choice criteria must be a nonempty option map",
        ),
        (
            json!({"level": {"type": "score", "instructions": "x", "criteria": []}}),
            "Invalid argument for parameter questions.level: score criteria must contain at least one ordered level",
        ),
    ];
    for (questions, expected) in cases {
        let options = DecideOptions::new("text", serde_json::from_value(questions).unwrap());
        let error = decide(&model, options).await.unwrap_err();
        assert!(matches!(error, AiMuxError::InvalidArgument { .. }));
        assert_eq!(message(error), expected);
    }
    assert!(
        serde_json::from_value::<DecisionQuestion>(
            json!({"type": "boolean", "instructions": "x", "criteria": {"maybe": "?"}})
        )
        .is_err(),
        "validate-decision.ts:94-105: boolean criteria only describe true and false"
    );
    assert_eq!(model.calls(), 0);
}

/// `decide.ts:79-88` and
/// `@ai-sdk/provider@4.0.22 src/errors/decision-unsupported-question-type-error.ts:18-31`.
#[tokio::test]
async fn unsupported_question_types_fail_before_the_model_is_called() {
    let mut model = TestModel::new(|_| Ok(valid()));
    model.supported = &[DecisionQuestionType::Choice, DecisionQuestionType::Score];
    let error = decide(&model, options()).await.unwrap_err();
    assert!(matches!(error, AiMuxError::UnsupportedFunctionality(_)));
    assert_eq!(
        message(error),
        "Question \"boolean\" has type \"boolean\", which is not supported by provider \"test-provider\" and model \"test-model\"."
    );
    assert_eq!(model.calls(), 0);
}

/// `decide.ts:138-167`: the model receives the normalized state, questions,
/// headers and provider options.
#[tokio::test]
async fn the_model_receives_the_call_options() {
    let model = TestModel::new(|_| Ok(valid()));
    let mut options = DecideOptions::new(
        DecisionState::Parts(vec![
            DecisionStatePart::json(json!(["a", {"b": 1}])),
            DecisionStatePart::text("inspect"),
        ]),
        questions(),
    );
    options.headers = Some([("x-test".to_string(), "1".to_string())].into());
    options.max_output_tokens = Some(512);
    options.reasoning = Some(aimux_provider::types::ReasoningEffort::Max);
    options.provider_options = Some(
        [(
            "test".to_string(),
            json!({"temperature": 0}).as_object().unwrap().clone(),
        )]
        .into(),
    );
    decide(&model, options.clone()).await.unwrap();
    let seen = model.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].state,
        vec![
            DecisionModelV4StatePart::json(json!(["a", {"b": 1}])),
            DecisionModelV4StatePart::text("inspect"),
        ]
    );
    assert_eq!(
        serde_json::to_value(&seen[0].questions).unwrap(),
        serde_json::to_value(&options.questions).unwrap()
    );
    assert_eq!(seen[0].headers, options.headers);
    assert_eq!(seen[0].provider_options, options.provider_options);
    assert_eq!(seen[0].max_output_tokens, Some(512));
    assert_eq!(
        seen[0].reasoning,
        Some(aimux_provider::types::ReasoningEffort::Max)
    );
}

/// `decide.ts:80-84`: `maxOutputTokens` must be at least 1.
#[tokio::test]
async fn max_output_tokens_must_be_positive() {
    let model = TestModel::new(|_| Ok(valid()));
    let mut options = options();
    options.max_output_tokens = Some(0);
    let error = decide(&model, options).await.unwrap_err();
    assert!(
        matches!(&error, AiMuxError::InvalidArgument { message, .. }
            if message == "Invalid argument for parameter maxOutputTokens: maxOutputTokens must be >= 1"),
        "{error:?}"
    );
    assert_eq!(model.calls(), 0);
}

/// `decide.ts:91-94,138-147`: transient failures are retried, twice by
/// default.
#[tokio::test(start_paused = true)]
async fn transient_failures_are_retried_twice_by_default() {
    let model = TestModel::new(|_| Err(retryable()));
    let error = decide(&model, options()).await.unwrap_err();
    assert!(matches!(error, AiMuxError::Retry(_)));
    assert_eq!(model.calls(), 3);

    let model = TestModel::new(|call| {
        if call == 0 {
            Err(retryable())
        } else {
            Ok(valid())
        }
    });
    let mut options = options();
    options.max_retries = Some(1);
    decide(&model, options).await.unwrap();
    assert_eq!(model.calls(), 2);
}

/// `decide.ts:149-154`: answers are validated after the retries, so an
/// invalid answer is not retried.
#[tokio::test]
async fn answers_are_validated_once_after_the_retries() {
    let model = TestModel::new(|_| {
        Ok(result(answers(
            json!({"choice": {"type": "choice", "choice": "yes"}}),
        )))
    });
    let error = decide(&model, options()).await.unwrap_err();
    assert!(matches!(error, AiMuxError::InvalidResponseData { .. }));
    assert_eq!(
        message(error),
        "Decision must return exactly one answer for every question."
    );
    assert_eq!(model.calls(), 1);
}

/// `decide.ts:166-186`: usage totals only known counts; the response
/// timestamp defaults to now and its model id to the model's.
#[tokio::test]
async fn the_result_completes_usage_and_response() {
    let model = TestModel::new(|call| {
        let mut result = valid();
        result.warnings = vec![aimux_provider::types::Warning::Other {
            message: "note".into(),
        }];
        result.rounding = Some(DecisionRounding {
            probability_decimals: Some(2),
            score_decimals: None,
        });
        result.provider_metadata = Some(
            [(
                "test".to_string(),
                json!({"a": 1}).as_object().unwrap().clone(),
            )]
            .into(),
        );
        if call == 0 {
            result.usage = Some(DecisionUsage {
                input_tokens: Some(10),
                output_tokens: Some(2),
            });
        } else {
            result.usage = Some(DecisionUsage {
                input_tokens: Some(10),
                output_tokens: None,
            });
            result.response = Some(ResponseInfo {
                id: Some("resp-1".into()),
                timestamp: Some("2026-01-01T00:00:00Z".parse().unwrap()),
                model_id: Some("served".into()),
                ..Default::default()
            });
        }
        Ok(result)
    });
    let first = decide(&model, options()).await.unwrap();
    assert_eq!(
        first.usage,
        DecideUsage {
            input_tokens: Some(10),
            output_tokens: Some(2),
            total_tokens: Some(12),
        }
    );
    assert!(first.response.timestamp.is_some());
    assert_eq!(first.response.model_id.as_deref(), Some("test-model"));
    assert_eq!(first.warnings.len(), 1);
    assert_eq!(first.rounding.unwrap().probability_decimals, Some(2));
    assert_eq!(first.provider_metadata.unwrap()["test"]["a"], 1);
    assert_eq!(
        first.answers.keys().collect::<Vec<_>>(),
        ["choice", "score", "boolean"]
    );

    let second = decide(&model, options()).await.unwrap();
    assert_eq!(second.usage.total_tokens, None);
    assert_eq!(second.response.id.as_deref(), Some("resp-1"));
    assert_eq!(
        second
            .response
            .timestamp
            .map(|time| time.to_string())
            .as_deref(),
        Some("2026-01-01T00:00:00.000Z")
    );
    assert_eq!(second.response.model_id.as_deref(), Some("served"));
    let value = serde_json::to_value(&second).unwrap();
    assert_eq!(
        value["answers"]["boolean"],
        json!({"type": "boolean", "probability": 0.25})
    );
}

fn check(
    questions: &DecisionQuestions,
    answers_json: serde_json::Value,
    rounding: Option<DecisionRounding>,
) -> Result<(), String> {
    validate_decision_answers(questions, &answers(answers_json), rounding).map_err(message)
}

/// `validate-decision.ts:197-295`, message by message.
#[test]
fn invalid_answers_report_the_upstream_messages() {
    let questions = questions();
    let base = json!({
        "choice": {"type": "choice", "choice": "yes", "probabilities": {"yes": 0.75, "no": 0.25}},
        "score": {"type": "score", "score": 0.6, "probabilities": {"0": 0.4, "1": 0.6}},
        "boolean": {"type": "boolean", "probability": 0.25}
    });
    check(&questions, base.clone(), None).unwrap();
    let cases: [(&str, serde_json::Value, &str); 10] = [
        (
            "extra",
            json!({"type": "boolean", "probability": 0.5}),
            "Decision must return exactly one answer for every question.",
        ),
        (
            "boolean",
            json!({"type": "choice", "choice": "yes"}),
            "Question \"boolean\" returned an answer with the wrong type.",
        ),
        (
            "choice",
            json!({"type": "choice", "choice": "maybe"}),
            "Question \"choice\" selected an unknown option.",
        ),
        (
            "choice",
            json!({"type": "choice", "choice": "yes", "probabilities": {"yes": 1.0}}),
            "Question \"choice\" must have a complete distribution of finite probabilities in [0, 1].",
        ),
        (
            "choice",
            json!({"type": "choice", "choice": "yes", "probabilities": {"yes": 1.5, "no": -0.5}}),
            "Question \"choice\" must have a complete distribution of finite probabilities in [0, 1].",
        ),
        (
            "choice",
            json!({"type": "choice", "choice": "yes", "probabilities": {"yes": 0.75, "no": 0.3}}),
            "Question \"choice\" probabilities must sum to 1 within the declared rounding precision.",
        ),
        (
            "choice",
            json!({"type": "choice", "choice": "no", "probabilities": {"yes": 0.75, "no": 0.25}}),
            "Question \"choice\" did not select a highest-probability option.",
        ),
        (
            "score",
            json!({"type": "score", "score": 1.5}),
            "Question \"score\" score must be in [0, 1].",
        ),
        (
            "score",
            json!({"type": "score", "score": 0.5, "probabilities": {"0": 0.4, "1": 0.6}}),
            "Question \"score\" score must equal the probability-weighted mean within the declared rounding precision.",
        ),
        (
            "boolean",
            json!({"type": "boolean", "probability": 1.25}),
            "Question \"boolean\" must return P(true) as a finite probability in [0, 1].",
        ),
    ];
    for (id, answer, expected) in cases {
        let mut answers = base.clone();
        answers[id] = answer;
        assert_eq!(check(&questions, answers, None).unwrap_err(), expected);
    }
    let mut missing = base.clone();
    missing.as_object_mut().unwrap().remove("score");
    assert_eq!(
        check(&questions, missing, None).unwrap_err(),
        "Decision must return exactly one answer for every question."
    );
    // validate-decision.ts:185-194
    for decimals in [16, 99] {
        assert_eq!(
            check(
                &questions,
                base.clone(),
                Some(DecisionRounding {
                    probability_decimals: Some(decimals),
                    score_decimals: None,
                })
            )
            .unwrap_err(),
            "Decision rounding decimals must be integers between 0 and 15."
        );
    }
}

/// A Score question with `levels` ordered levels.
fn score_questions(levels: usize) -> DecisionQuestions {
    let criteria: Vec<Option<DecisionInput>> = (0..levels)
        .map(|index| Some(format!("level-{index}").into()))
        .collect();
    IndexMap::from([(
        "score".to_string(),
        DecisionQuestion::Score {
            instructions: Some("score".into()),
            criteria,
        },
    )])
}

fn score_answer(score: f64, probabilities: &[f64]) -> serde_json::Value {
    let probabilities: serde_json::Map<String, serde_json::Value> = probabilities
        .iter()
        .enumerate()
        .map(|(index, p)| (index.to_string(), json!(p)))
        .collect();
    json!({"score": {"type": "score", "score": score, "probabilities": probabilities}})
}

/// `validate-decision.ts:9,168,272-278`: an absolute tolerance of 1e-6,
/// plus half a unit in the last declared place per rounded value.
#[test]
fn scores_must_agree_with_distributions_allowing_rounding() {
    let rounding = Some(DecisionRounding {
        probability_decimals: Some(2),
        score_decimals: Some(2),
    });
    for (probabilities, score, valid) in [
        (vec![1.0, 0.0], 1.0, false),
        (vec![0.0, 1.0], 0.0, false),
        (vec![1.0, 0.0], 0.0, true),
        (vec![0.3, 0.7], 0.8, false),
        (vec![0.33, 0.33, 0.33], 1.0, true),
        (vec![0.0, 0.34, 0.67], 1.67, true),
        (vec![1.0, 0.0], 0.011, false),
    ] {
        let questions = score_questions(probabilities.len());
        assert_eq!(
            check(&questions, score_answer(score, &probabilities), rounding).is_ok(),
            valid,
            "score={score}, probabilities={probabilities:?}"
        );
    }
}

/// `validate-decision.ts:185-196`: the probability and score precisions
/// are declared separately.
#[test]
fn precision_is_explicit_and_independent_for_probabilities_and_scores() {
    let questions = score_questions(2);
    let rounding = |probability_decimals, score_decimals| {
        Some(DecisionRounding {
            probability_decimals,
            score_decimals,
        })
    };
    let answer = score_answer(0.76, &[0.25, 0.75]);
    assert!(check(&questions, answer.clone(), None).is_err());
    assert!(check(&questions, answer.clone(), rounding(None, Some(1))).is_ok());
    assert!(check(&questions, answer, rounding(None, Some(2))).is_err());
    let answer = score_answer(0.754, &[0.25, 0.75]);
    assert!(check(&questions, answer.clone(), rounding(Some(2), None)).is_ok());
    assert!(check(&questions, answer.clone(), rounding(Some(4), None)).is_err());
    assert!(check(&questions, answer, rounding(Some(16), None)).is_err());
}

/// `validate-decision.ts:8-9`: provider output is never renormalized;
/// float32 softmax noise stays within the absolute tolerance.
#[test]
fn native_float32_softmax_noise_is_not_decimal_rounding() {
    let questions = score_questions(3);
    let probabilities = [f64::from(0.1_f32), f64::from(0.2_f32), f64::from(0.7_f32)];
    check(
        &questions,
        score_answer(f64::from(1.6_f32), &probabilities),
        None,
    )
    .unwrap();
    assert!(check(&questions, score_answer(1.601, &probabilities), None).is_err());
}

#[tokio::test]
async fn already_aborted_request_does_not_start_provider() {
    let model = TestModel::pending();
    let mut options = options();
    let signal = AbortSignal::new();
    signal.abort();
    options.abort_signal = Some(signal);
    assert!(matches!(
        decide(&model, options).await,
        Err(AiMuxError::Aborted(_))
    ));
    assert_eq!(model.calls(), 0);
}

#[tokio::test]
async fn abort_cancels_in_flight_decision() {
    let model = TestModel::pending();
    let signal = AbortSignal::new();
    let mut options = options();
    options.abort_signal = Some(signal.clone());
    let abort = async {
        tokio::task::yield_now().await;
        signal.abort();
    };
    let (result, ()) = tokio::join!(decide(&model, options), abort);
    assert!(matches!(result, Err(AiMuxError::Aborted(_))));
    assert_eq!(model.calls(), 1);
}

#[tokio::test(start_paused = true)]
async fn total_timeout_bounds_pending_attempt() {
    let model = TestModel::pending();
    let mut options = options();
    options.timeout = Some(aimux_provider::options::TimeoutConfiguration {
        total_ms: Some(10),
        ..Default::default()
    });
    assert!(matches!(
        decide(&model, options).await,
        Err(AiMuxError::Timeout(_))
    ));
    assert_eq!(model.calls(), 1);
}

/// `ai@7.1.1 src/decide/decide.test.ts:165-184`: refused questions fail with
/// the refusal error in question-map order without retrying.
#[tokio::test]
async fn refused_questions_fail_without_retrying() {
    for (refused, expected) in [
        (
            vec!["choice"],
            r#"Decision model "test-model" from provider "test-provider" refused question "choice"."#,
        ),
        (
            vec!["choice", "boolean"],
            r#"Decision model "test-model" from provider "test-provider" refused questions "choice", "boolean"."#,
        ),
    ] {
        let refused_clone = refused.clone();
        let model = TestModel::new(move |_| {
            let mut res = valid();
            for id in &refused_clone {
                res.answers
                    .insert((*id).to_owned(), DecisionAnswer::Refusal);
            }
            Ok(res)
        });
        let error = decide(&model, options()).await.unwrap_err();
        assert!(
            matches!(&error, AiMuxError::Other { message, .. } if message == expected),
            "got {error:?}"
        );
        assert_eq!(model.calls(), 1);
    }
}

/// `ai@7.1.1 src/decide/decide.test.ts:251-273`: Boolean questions without
/// instructions require at least one non-null criterion.
#[tokio::test]
async fn boolean_without_instructions_requires_non_null_criterion() {
    let model = TestModel::new(|_| Ok(valid()));
    for criteria in [
        json!(null),
        json!({}),
        json!({"true": null}),
        json!({"false": null}),
        json!({"true": null, "false": null}),
    ] {
        let q: DecisionQuestions = serde_json::from_value(json!({
            "refund": { "type": "boolean", "criteria": criteria }
        }))
        .unwrap();
        let error = decide(&model, DecideOptions::new("text", q))
            .await
            .unwrap_err();
        assert!(matches!(error, AiMuxError::InvalidArgument { .. }));
        assert_eq!(
            message(error),
            "Invalid argument for parameter questions.refund: boolean questions require instructions or at least one non-null criterion"
        );
    }
    assert_eq!(model.calls(), 0);
}

/// `ai@7.1.1 src/decide/decide.test.ts:462-491`: a selected choice within
/// declared probability rounding is accepted.
#[test]
fn accepts_selected_choice_within_declared_probability_rounding() {
    let questions: DecisionQuestions = serde_json::from_value(json!({
        "topic": {
            "type": "choice",
            "instructions": "Team?",
            "criteria": { "billing": null, "support": null, "other": null }
        }
    }))
    .unwrap();
    let answers = json!({
        "topic": {
            "type": "choice",
            "choice": "support",
            "probabilities": { "billing": 0.44, "support": 0.43, "other": 0.13 }
        }
    });
    check(
        &questions,
        answers.clone(),
        Some(DecisionRounding {
            probability_decimals: Some(2),
            score_decimals: None,
        }),
    )
    .unwrap();
    assert!(check(&questions, answers, None).is_err());
}

/// `ai@7.1.1 src/decide/decide.test.ts:769-817`: ordered multimodal state
/// parts normalize file shorthands and empty array is an empty part list.
#[tokio::test]
async fn normalizes_multimodal_state_parts_and_empty_array() {
    let model = TestModel::new(|_| Ok(valid()));
    let png_bytes = vec![0x89, 0x50, 0x4e, 0x47];
    let opts = DecideOptions::new(
        DecisionState::Parts(vec![
            DecisionStatePart::text(""),
            DecisionStatePart::json(json!([1, null, { "label": "package" }])),
            DecisionStatePart::File {
                media_type: "image".into(),
                data: FilePartData::Tagged(FileData::Data {
                    data: FileBytes::Binary(png_bytes.clone()),
                }),
                filename: Some("package.png".into()),
                provider_options: None,
            },
            DecisionStatePart::File {
                media_type: "image".into(),
                data: FilePartData::String("data:image/png;base64,iVBORw==".into()),
                filename: None,
                provider_options: None,
            },
            DecisionStatePart::text("Inspect both images."),
        ]),
        questions(),
    );
    decide(&model, opts).await.unwrap();
    assert_eq!(
        model.seen.lock().unwrap()[0].state,
        vec![
            DecisionModelV4StatePart::Text(TextPart {
                text: String::new(),
                provider_options: None,
            }),
            DecisionModelV4StatePart::json(json!([1, null, { "label": "package" }])),
            DecisionModelV4StatePart::File(FilePart {
                media_type: "image/png".into(),
                data: FileData::Data {
                    data: FileBytes::Binary(png_bytes),
                },
                filename: Some("package.png".into()),
                provider_options: None,
            }),
            DecisionModelV4StatePart::File(FilePart {
                media_type: "image/png".into(),
                data: FileData::Data {
                    data: FileBytes::Base64("iVBORw==".into()),
                },
                filename: None,
                provider_options: None,
            }),
            DecisionModelV4StatePart::text("Inspect both images."),
        ]
    );

    // `decide.test.ts:813-817`: empty array is an empty list of state parts.
    decide(
        &model,
        DecideOptions::new(DecisionState::Parts(Vec::new()), questions()),
    )
    .await
    .unwrap();
    assert_eq!(model.seen.lock().unwrap()[1].state, Vec::new());

    // Text and object shorthands normalize to single text/json parts.
    decide(
        &model,
        DecideOptions::new("Inspect this package.", questions()),
    )
    .await
    .unwrap();
    assert_eq!(
        model.seen.lock().unwrap()[2].state,
        vec![DecisionModelV4StatePart::text("Inspect this package.")]
    );
    decide(
        &model,
        DecideOptions::new(
            json!({ "product": "glass vase" })
                .as_object()
                .unwrap()
                .clone(),
            questions(),
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        model.seen.lock().unwrap()[3].state,
        vec![DecisionModelV4StatePart::json(
            json!({ "product": "glass vase" })
        )]
    );
}

/// `ai@7.1.1 src/decide/decide.test.ts:819-885`: remote file URLs download
/// only when `download` is provided and fail without I/O when omitted.
#[tokio::test]
async fn downloads_remote_file_urls_only_when_download_hook_is_provided() {
    let model = TestModel::new(|_| Ok(valid()));
    let url_opts = || {
        DecideOptions::new(
            DecisionState::Parts(vec![DecisionStatePart::file_url(
                "https://example.com/package.png",
                "image",
            )]),
            questions(),
        )
    };

    // Without `download`, fails before model I/O with exact upstream message.
    let error = decide(&model, url_opts()).await.unwrap_err();
    assert!(
        matches!(&error, AiMuxError::Other { message, .. }
            if message == "URL file state requires experimental_download. For untrusted URLs, use createDownload({ fetch }) with a transport that validates DNS at connection time."),
        "got {error:?}"
    );
    assert_eq!(model.calls(), 0);

    // With `download`, downloads the URL and forwards bytes + resolved mediaType.
    let png_bytes = vec![0x89, 0x50, 0x4e, 0x47];
    let seen_planned = std::sync::Arc::new(Mutex::new(Vec::<PlannedDownload>::new()));
    let seen_clone = seen_planned.clone();
    let bytes_clone = png_bytes.clone();
    let mut opts = url_opts();
    opts.download = Some(DownloadFunction::new(move |requests| {
        seen_clone.lock().unwrap().extend(requests.clone());
        let data = bytes_clone.clone();
        async move {
            Ok(requests
                .into_iter()
                .map(|_| {
                    Some(DownloadedFile {
                        data: data.clone(),
                        media_type: Some("image/png".into()),
                    })
                })
                .collect())
        }
    }));
    decide(&model, opts).await.unwrap();
    assert_eq!(
        *seen_planned.lock().unwrap(),
        vec![PlannedDownload {
            url: "https://example.com/package.png".into(),
            is_url_supported_by_model: false,
        }]
    );
    assert_eq!(
        model.seen.lock().unwrap()[0].state,
        vec![DecisionModelV4StatePart::File(FilePart {
            media_type: "image/png".into(),
            data: FileData::Data {
                data: FileBytes::Binary(png_bytes),
            },
            filename: None,
            provider_options: None,
        })]
    );

    // When `download` fails, stops before provider I/O.
    let model = TestModel::new(|_| Ok(valid()));
    let mut failing = url_opts();
    failing.download = Some(DownloadFunction::new(|_| async {
        Err(AiMuxError::other(
            "download failed with HTTP status 404 Not Found",
        ))
    }));
    let err = decide(&model, failing).await.unwrap_err();
    assert!(matches!(&err, AiMuxError::Other { message, .. } if message.contains("404")));
    assert_eq!(model.calls(), 0);
}

/// `ai@7.1.1 src/decide/unsupported-box.test.ts`: unsupported question types
/// are rejected before downloading URL state or calling the provider.
#[tokio::test]
async fn rejects_unsupported_question_types_before_downloading_files() {
    let mut model = TestModel::new(|_| Ok(valid()));
    model.supported = DecisionQuestionType::LANGUAGE_MODEL;
    let download_calls = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = download_calls.clone();
    let mut opts = DecideOptions::new(
        DecisionState::Parts(vec![DecisionStatePart::file_url(
            "https://example.com/cat.png",
            "image/png",
        )]),
        serde_json::from_value(json!({
            "target": { "type": "box", "instructions": "The cat" }
        }))
        .unwrap(),
    );
    opts.download = Some(DownloadFunction::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        async { Ok(Vec::new()) }
    }));
    let error = decide(&model, opts).await.unwrap_err();
    assert!(matches!(error, AiMuxError::UnsupportedFunctionality(_)));
    assert_eq!(download_calls.load(Ordering::SeqCst), 0);
    assert_eq!(model.calls(), 0);
}
