use indexmap::IndexMap;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::observation::{CallInput, CallOutcome, OperationKind, enter_operation};
use crate::operation::OperationSettings;
use crate::util::{retry, timeout};
use aimux_provider::AbortSignal;
use aimux_provider::decision_model::{
    DecisionAnswer, DecisionCallOptions, DecisionInput, DecisionModel, DecisionQuestions,
    DecisionRounding, unsupported_question_type_error, validate_decision_answers,
    validate_decision_input,
};
use aimux_provider::error::AiMuxError;
use aimux_provider::shared::{
    ResponseInfo, SharedHeaders, SharedProviderMetadata, SharedProviderOptions, Warning,
};

/// Options of [`decide`]: the call options plus the operation settings
/// (`ai@7.0.128 src/decide/decide.ts:53-61`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DecideOptions {
    pub state: DecisionInput,
    pub questions: DecisionQuestions,
    /// Maximum output tokens for supported models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    /// Reasoning effort for supported models. Language-model adapters default
    /// to `none`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<aimux_provider::types::ReasoningEffort>,
    /// Maximum retries for transient provider failures. Defaults to 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    /// Operation deadline (aimux extension).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<aimux_provider::options::TimeoutConfiguration>,
    #[serde(skip)]
    pub abort_signal: Option<AbortSignal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<SharedHeaders>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_options: Option<SharedProviderOptions>,
}

impl DecideOptions {
    /// Options with only a state and questions.
    #[must_use]
    pub fn new(state: impl Into<DecisionInput>, questions: DecisionQuestions) -> Self {
        Self {
            state: state.into(),
            questions,
            max_output_tokens: None,
            reasoning: None,
            max_retries: None,
            timeout: None,
            abort_signal: None,
            headers: None,
            provider_options: None,
        }
    }
}

/// Token usage of a decision, with the total when both counts are known
/// (`ai@7.0.128 src/decide/decision-result.ts:27-31`): an unknown count is
/// `undefined` there, so it is omitted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecideUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u32>,
}

/// The result of [`decide`] (`DecisionResult` of
/// `ai@7.0.128 src/decide/decision-result.ts:22-39`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecideResult {
    pub answers: IndexMap<String, DecisionAnswer>,
    pub usage: DecideUsage,
    #[serde(default)]
    pub warnings: Vec<Warning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounding: Option<DecisionRounding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<SharedProviderMetadata>,
    /// The model's response information; the timestamp defaults to the end of
    /// the call and the model id to the model's.
    pub response: ResponseInfo,
}

fn check_abort(signal: Option<&AbortSignal>) -> Result<(), AiMuxError> {
    match signal {
        Some(signal) if signal.is_aborted() => Err(AiMuxError::from_abort_signal(signal)),
        _ => Ok(()),
    }
}

/// Decide answers to typed questions against one shared state
/// (`ai@7.0.128 src/decide/decide.ts:36-200`).
///
/// In order: the input is validated; a question whose type the model does
/// not support is rejected before any I/O; the model is called with retries
/// (`max_retries`, default 2) within the timeout; the answers are validated
/// after the retries, so invalid answers are not retried. The response
/// timestamp defaults to now and its model id to the model's. With a
/// recorder installed, the call is recorded with its options and result.
///
/// The operation's telemetry callbacks and tracing are not part of this
/// port.
///
/// # Errors
///
/// `InvalidArgument` for an invalid request, `UnsupportedFunctionality` for
/// an unsupported question type, provider and transport errors, retry
/// exhaustion, timeout, abort, and `InvalidResponseData` for invalid answers.
pub async fn decide(
    model: &dyn DecisionModel,
    options: DecideOptions,
) -> Result<DecideResult, AiMuxError> {
    // The operation settings a model below the decision reads, as in
    // `generate_text` (a language model under `DecisionLanguageModel` may be
    // a router whose children take the retry count from them).
    let settings = OperationSettings {
        max_retries: options.max_retries,
        timeout: options.timeout,
        session_id: None,
    };
    let mut active = enter_operation(
        OperationKind::Decision,
        model.provider(),
        model.model_id(),
        &settings,
    );
    let recorder = crate::recording::attach_legacy_recorder(&mut active);
    let call_id = active.call_id().to_owned();
    let mut legacy_input_recorded = false;

    let result = async {
        validate_decision_input(&options.questions)?;
        if options.max_output_tokens == Some(0) {
            return Err(AiMuxError::invalid_argument(
                "Invalid argument for parameter maxOutputTokens: maxOutputTokens must be >= 1",
            ));
        }
        for (id, question) in &options.questions {
            let question_type = question.question_type();
            if !model.supported_question_types().contains(&question_type) {
                return Err(unsupported_question_type_error(
                    id,
                    question_type,
                    model.provider(),
                    model.model_id(),
                ));
            }
        }
        let op_timeout = timeout::OperationTimeout::new(options.timeout.unwrap_or_default())?;
        let abort_signal = options.abort_signal.clone();
        let retries = retry::prepare_retries(options.max_retries, abort_signal.clone());
        active.emit_input(CallInput::Decision { options: &options });
        if let Some(rec) = &recorder {
            rec.record_decision_input(&call_id, &options, model.provider(), model.model_id());
            rec.record_provider(
                &call_id,
                &crate::recording::ProviderRecord::from_model(model.provider(), model.model_id()),
            );
            legacy_input_recorded = true;
        }
        let call = DecisionCallOptions {
            state: options.state,
            questions: options.questions,
            max_output_tokens: options.max_output_tokens,
            reasoning: options.reasoning,
            abort_signal: abort_signal.clone(),
            headers: options.headers,
            provider_options: options.provider_options,
        };
        settings
            .scope(timeout::run(
                active.run_scoped(retries.retry(|| async {
                    check_abort(abort_signal.as_ref())?;
                    model.do_decide(&call).await
                })),
                abort_signal.as_ref(),
                op_timeout,
            ))
            .await
            .and_then(|result| {
                check_abort(abort_signal.as_ref())?;
                validate_decision_answers(&call.questions, &result.answers, result.rounding)?;
                let usage = result.usage.unwrap_or_default();
                let mut response = result.response.unwrap_or_default();
                response
                    .timestamp
                    .get_or_insert_with(aimux_provider::timestamp::Timestamp::now);
                response
                    .model_id
                    .get_or_insert_with(|| model.model_id().to_owned());
                Ok(DecideResult {
                    answers: result.answers,
                    usage: DecideUsage {
                        input_tokens: usage.input_tokens,
                        output_tokens: usage.output_tokens,
                        total_tokens: usage
                            .input_tokens
                            .zip(usage.output_tokens)
                            .and_then(|(input, output)| input.checked_add(output)),
                    },
                    warnings: result.warnings,
                    rounding: result.rounding,
                    provider_metadata: result.provider_metadata,
                    response,
                })
            })
    }
    .await;

    if legacy_input_recorded && let Some(rec) = recorder {
        let outcome = match &result {
            Ok(result) => crate::recording::OutcomeRecord {
                status: crate::recording::OutcomeStatus::Success,
                usage: serde_json::to_value(result.usage).ok(),
                decision_result: serde_json::to_value(result)
                    .ok()
                    .map(aimux_provider_utils::redact_json),
                ..Default::default()
            },
            Err(error) => crate::recording::OutcomeRecord::from_error(error),
        };
        rec.record_transport_closed(&call_id);
        rec.record_outcome(&call_id, &outcome);
    }
    active.finish_result(&result, |result| CallOutcome::Decision { result });
    result
}
