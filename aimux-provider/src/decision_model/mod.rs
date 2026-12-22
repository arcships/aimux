//! Typed decisions: Choice, Score and Boolean answers against one shared
//! state.
//!
//! [`DecisionModel`] is the provider contract, the AI SDK's
//! `DecisionModelV4` (`@ai-sdk/provider@4.0.40 src/decision-model/v4/`).
//! `decide` is the operation (`ai@7.1.1 src/decide/decide.ts`): it
//! validates the input, rejects unsupported question types before any I/O,
//! prepares multimodal state (downloading remote file URLs only when a
//! download function is provided), retries the model call, and validates the
//! answers (and checks for refusals) after the retries.
//!
//! Retries, the timeout and recording are operation settings
//! (`DecideOptions`); the model call runs inside `OperationSettings::scope`,
//! as `generate_text`'s does. What a provider needs beyond the V4 call options
//! (typed choice values, runtime protocols) goes in its `provider_options`;
//! what it reports beyond the V4 result (probability source, confidence) goes
//! in its `provider_metadata`.

mod state;
mod validate;

use async_trait::async_trait;
use indexmap::IndexMap;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::AbortSignal;
use crate::error::AiMuxError;
use crate::shared::{
    JsonObject, ResponseInfo, SharedHeaders, SharedProviderMetadata, SharedProviderOptions, Warning,
};
use crate::types::ReasoningEffort;

pub use state::{DecisionModelV4State, DecisionModelV4StatePart, DecisionState, DecisionStatePart};
pub use validate::{validate_decision_answers, validate_decision_input};

/// Content for decision instructions and criteria descriptions
/// (`DecisionModelV4Input`, `@ai-sdk/provider@4.0.40 src/decision-model/v4/decision-model-v4-question.ts:4-7`:
/// a string, a JSON object or a JSON array).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
#[schemars(extend("x-aimux-codec" = "ordered-untagged"))]
pub enum DecisionInput {
    Text(String),
    Object(JsonObject),
    Array(Vec<Value>),
}

impl From<&str> for DecisionInput {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<String> for DecisionInput {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

/// The kind of a question (`DecisionModelV4Question['type']`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum DecisionQuestionType {
    Choice,
    Score,
    Box,
    Boolean,
}

impl DecisionQuestionType {
    /// Every question type.
    pub const ALL: &'static [Self] = &[Self::Choice, Self::Score, Self::Box, Self::Boolean];

    /// The types a language-model adapter can answer: Choice, Score and
    /// Boolean (`decision-language-model.ts:20`).
    pub const LANGUAGE_MODEL: &'static [Self] = &[Self::Choice, Self::Score, Self::Boolean];

    /// The wire name (`"choice"`, `"score"`, `"box"`, `"boolean"`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Choice => "choice",
            Self::Score => "score",
            Self::Box => "box",
            Self::Boolean => "boolean",
        }
    }
}

/// The optional descriptions of a Boolean question's outcomes. An absent key
/// and an explicit `null` differ: `Some(None)` is `null` (no description).
/// Other keys are rejected: Boolean criteria may only describe `true` and
/// `false` (`ai@7.0.128 src/decide/validate-decision.ts:94-105`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DecisionBooleanCriteria {
    #[serde(
        rename = "true",
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<Option<DecisionInput>>", extend("x-aimux-codec" = "presence"))]
    pub true_: Option<Option<DecisionInput>>,
    #[serde(
        rename = "false",
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(with = "Option<Option<DecisionInput>>", extend("x-aimux-codec" = "presence"))]
    pub false_: Option<Option<DecisionInput>>,
}

fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// A judgment to make about the shared state (`DecisionModelV4Question`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DecisionQuestion {
    Choice {
        /// May be omitted or `null` when the provider supports criteria-only
        /// judgments.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<DecisionInput>,
        /// Nonempty map of option names to descriptions; `None` means no
        /// description. Insertion order is the option order.
        criteria: IndexMap<String, Option<DecisionInput>>,
    },
    Score {
        /// May be omitted or `null` when the provider supports criteria-only
        /// judgments.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<DecisionInput>,
        /// At least one ordered level, indexed from zero.
        criteria: Vec<Option<DecisionInput>>,
    },
    Box {
        /// May be omitted or `null` when the provider supports it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<DecisionInput>,
    },
    Boolean {
        /// May be omitted or `null` when the criteria define the judgment.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<DecisionInput>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        criteria: Option<DecisionBooleanCriteria>,
    },
}

impl DecisionQuestion {
    /// The kind of this question.
    #[must_use]
    pub fn question_type(&self) -> DecisionQuestionType {
        match self {
            Self::Choice { .. } => DecisionQuestionType::Choice,
            Self::Score { .. } => DecisionQuestionType::Score,
            Self::Box { .. } => DecisionQuestionType::Box,
            Self::Boolean { .. } => DecisionQuestionType::Boolean,
        }
    }

    /// The question's instructions.
    #[must_use]
    pub fn instructions(&self) -> Option<&DecisionInput> {
        match self {
            Self::Choice { instructions, .. }
            | Self::Score { instructions, .. }
            | Self::Box { instructions }
            | Self::Boolean { instructions, .. } => instructions.as_ref(),
        }
    }
}

/// Questions by id; insertion order is the question order.
pub type DecisionQuestions = IndexMap<String, DecisionQuestion>;

/// Options passed to [`DecisionModel::do_decide`]
/// (`DecisionModelV4CallOptions`,
/// `@ai-sdk/provider@4.0.40 src/decision-model/v4/decision-model-v4-call-options.ts:6-15`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionCallOptions {
    /// Ordered multimodal state parts (`DecisionModelV4State`).
    pub state: DecisionModelV4State,
    pub questions: DecisionQuestions,
    /// Maximum number of output tokens for the decision call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    /// Reasoning effort for supported models. Language-model adapters default
    /// to `none` when this is unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningEffort>,
    /// Abort signal for cancelling the call.
    #[serde(skip)]
    pub abort_signal: Option<AbortSignal>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<SharedHeaders>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_options: Option<SharedProviderOptions>,
}

impl DecisionCallOptions {
    /// Call options with only state parts and questions.
    #[must_use]
    pub fn new(state: DecisionModelV4State, questions: DecisionQuestions) -> Self {
        Self {
            state,
            questions,
            max_output_tokens: None,
            reasoning: None,
            abort_signal: None,
            headers: None,
            provider_options: None,
        }
    }
}

/// The answer to one question (`DecisionModelV4Answer`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum DecisionAnswer {
    Choice {
        /// The selected option, with maximal probability when a distribution
        /// exists.
        choice: String,
        /// Complete distribution over the question's options, when available.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        probabilities: Option<IndexMap<String, f64>>,
    },
    Score {
        /// Fractional position in `[0, levels - 1]`.
        score: f64,
        /// Complete distribution keyed by zero-based level indices as
        /// strings; when supplied, `score` is its probability-weighted mean.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        probabilities: Option<IndexMap<String, f64>>,
    },
    Box {
        /// Edges in `[0, 1]`, measured from the image's top-left corner.
        #[serde(rename = "box")]
        box_: DecisionBox,
    },
    Boolean {
        /// Model-estimated P(true), in `[0, 1]`. Not confidence in either
        /// outcome.
        probability: f64,
    },
    /// The model declined to answer this question. Valid for any question
    /// type.
    Refusal,
}

/// Box edges in `[0, 1]`, measured from the image's top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionBox {
    pub top: f64,
    pub bottom: f64,
    pub left: f64,
    pub right: f64,
}

/// Decimal places the provider rounded its output to; omit for full
/// precision. Validation allows half a unit in the last place per rounded
/// value (`decision-model-v4-result.ts:39-42`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionRounding {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probability_decimals: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score_decimals: Option<u32>,
}

/// Token usage reported by a decision model
/// (`decision-model-v4-result.ts:43-46`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u32>,
}

/// The result of [`DecisionModel::do_decide`] (`DecisionModelV4Result`,
/// `@ai-sdk/provider@4.0.22 src/decision-model/v4/decision-model-v4-result.ts:31-56`).
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DecisionResult {
    /// Exactly one answer per question, under the original question ids.
    pub answers: IndexMap<String, DecisionAnswer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rounding: Option<DecisionRounding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<DecisionUsage>,
    #[serde(default)]
    pub warnings: Vec<Warning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<SharedProviderMetadata>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<ResponseInfo>,
}

/// The experimental decision model contract
/// (`@ai-sdk/provider@4.0.22 src/decision-model/v4/decision-model-v4.ts:6-16`).
#[async_trait]
pub trait DecisionModel: Send + Sync {
    /// Specification version (always `"v4"`).
    fn specification_version(&self) -> &'static str {
        "v4"
    }

    /// Provider name, e.g. `"jev"` or `"google.evaluation"`.
    fn provider(&self) -> &str;

    /// Provider-specific model ID.
    fn model_id(&self) -> &str;

    /// Supported question types, used to reject unsupported calls before any
    /// I/O.
    fn supported_question_types(&self) -> &[DecisionQuestionType];

    /// Decide every answer against the same state. No partial results.
    ///
    /// # Errors
    ///
    /// Provider, transport and invalid response errors.
    async fn do_decide(&self, options: &DecisionCallOptions) -> Result<DecisionResult, AiMuxError>;
}

/// A model's `DecisionModelV4` properties as JSON, as the AI SDK names them
/// (`decision-model-v4.ts:7-11`): `{specificationVersion, provider, modelId,
/// supportedQuestionTypes}`. The bindings' `describe` returns this.
#[must_use]
pub fn decision_model_properties(model: &dyn DecisionModel) -> Value {
    serde_json::json!({
        "specificationVersion": model.specification_version(),
        "provider": model.provider(),
        "modelId": model.model_id(),
        "supportedQuestionTypes": model.supported_question_types(),
    })
}

/// The AI SDK's `DecisionUnsupportedQuestionTypeError`
/// (`@ai-sdk/provider@4.0.40 src/errors/decision-unsupported-question-type-error.ts:10-44`),
/// with its message. The error taxonomy has no variant for it (one would
/// ripple into the C ABI), so it is reported as unsupported functionality.
#[must_use]
pub fn unsupported_question_type_error(
    question_id: &str,
    question_type: DecisionQuestionType,
    provider: &str,
    model_id: &str,
) -> AiMuxError {
    AiMuxError::UnsupportedFunctionality(format!(
        "Question \"{question_id}\" has type \"{}\", which is not supported by provider \"{provider}\" and model \"{model_id}\".",
        question_type.as_str()
    ))
}

/// The AI SDK's `DecisionRefusalError`
/// (`@ai-sdk/provider@4.0.40 src/errors/decision-refusal-error.ts:10-38`),
/// with its exact upstream message. Like [`unsupported_question_type_error`],
/// the error taxonomy keeps the C ABI variant set fixed, reporting this via
/// [`AiMuxError::Other`].
#[must_use]
pub fn decision_refusal_error(question_ids: &[&str], provider: &str, model_id: &str) -> AiMuxError {
    let noun = if question_ids.len() == 1 {
        "question"
    } else {
        "questions"
    };
    let formatted_ids = question_ids
        .iter()
        .map(|id| serde_json::to_string(id).unwrap_or_else(|_| format!("\"{id}\"")))
        .collect::<Vec<_>>()
        .join(", ");
    AiMuxError::other(format!(
        "Decision model \"{model_id}\" from provider \"{provider}\" refused {noun} {formatted_ids}."
    ))
}

#[cfg(test)]
mod tests;
